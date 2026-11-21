import type { ReactNode } from "react"
import { LoaderCircleIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { ConnectAddress, ExternalLink, ForgetConnect, moment, Notice, PhaseBadge, RotateConnect } from "#web/connect/connect-parts"
import { ConnectSteps } from "#web/connect/connect-steps"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { CAP_NOTICE, HTTP3_STATES, KNOWN_NETWORKS, LAST_CHECK, locationChoiceSchema, TRANSPARENCY_CHECKED, TRANSPARENCY_UNKNOWN, TRUST_MODEL_LABEL, TRUST_MODEL_URL, TUNNEL_TRANSPORTS, type ConnectStatus, type LocationChoice } from "@/connect/api"
import type { ConnectPhase, ConnectProgress } from "@/connect/progress"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

export const CONNECT_SUMMARY = "A public HTTPS address for this server, through a relay."
export const CONNECT_OFF = "Enable connect to register with the relay and get a public HTTPS address."
export const LOCATION_ENABLES = "Choosing a location also enables connect."
export const NOT_ISSUED = "Not issued yet"

function Part({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <h4 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h4>
      {children}
    </section>
  )
}

function Row({ name, children, testId }: { name: string; children: ReactNode; testId?: string }) {
  return (
    <>
      <dt className="text-muted-foreground">{name}</dt>
      <dd className="min-w-0 break-words" data-testid={testId}>{children}</dd>
    </>
  )
}

function certificateText(validUntil: number | null, now: number): string {
  if (validUntil === null) return NOT_ISSUED
  return validUntil > now ? `Valid until ${moment(validUntil)}` : `Expired ${moment(validUntil)}`
}

function Connection({ status, now }: { status: ConnectStatus; now: number }) {
  const capped = status.client_networks_capped_until !== null && status.client_networks_capped_until > now
  return (
    <Part title="Connection">
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-xs">
        {status.tunnel_transport && <Row name="Tunnel" testId="connect-tunnel">{TUNNEL_TRANSPORTS[status.tunnel_transport]}</Row>}
        {status.http3 && <Row name="HTTP/3" testId="connect-http3">{HTTP3_STATES[status.http3]}</Row>}
        <Row name="Certificate" testId="connect-certificate">{certificateText(status.certificate_valid_until, now)}</Row>
        {status.relay && <Row name="Relay">{status.relay}</Row>}
      </dl>
      {capped && (
        <Notice tone="warning" data-testid="connect-cap">
          {CAP_NOTICE} {moment(status.client_networks_capped_until!)}. {KNOWN_NETWORKS}
        </Notice>
      )}
    </Part>
  )
}

/** When the Certificate Transparency watch last checked this device's names, or that the state is unknown. */
function Transparency({ transparency: { checked_at: checkedAt, error } }: { transparency: ConnectStatus["transparency"] }) {
  return (
    <Part title="Certificate Transparency">
      {error !== null && (
        <p className="text-xs text-muted-foreground" data-testid="connect-transparency">
          {TRANSPARENCY_UNKNOWN} {error}.{checkedAt !== null && <> {LAST_CHECK} {moment(checkedAt)}.</>}
        </p>
      )}
      {error === null && checkedAt !== null && <p className="text-xs text-muted-foreground" data-testid="connect-transparency">{TRANSPARENCY_CHECKED} {moment(checkedAt)}.</p>}
      <p className="text-xs"><ExternalLink href={TRUST_MODEL_URL}>{TRUST_MODEL_LABEL}</ExternalLink></p>
    </Part>
  )
}

interface DetailsProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  status: ConnectStatus
  progress: ConnectProgress
  phase: ConnectPhase
  label: string
  hold: string | null
  now: number
  onEnable: () => void
  onLocation: (location: LocationChoice) => void
}

/** Everything about connect: each setup step, the address, where and how it connects, and the actions that change it. */
export function ConnectDetails({ open, onOpenChange, status, progress, phase, label, hold, now, onEnable, onLocation }: DetailsProps) {
  const error = useApp((state) => state.connectError)
  const busy = useApp((state) => state.connectBusy)
  const change = useApp((state) => state.changeConnect)
  const pageHost = useApp((state) => state.connectPageHost)
  const active = status.state !== "off"
  const suspended = status.suspended !== null
  const returnFocus = useFocusReturn(open)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus} data-testid="connect-details">
        <DialogHeader>
          <div className="flex flex-wrap items-center gap-2">
            <DialogTitle>{CONNECT_INTERFACE}</DialogTitle>
            <PhaseBadge phase={phase} label={label} />
          </div>
          <DialogDescription>{CONNECT_SUMMARY}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          {progress.steps.length > 0 ? <ConnectSteps steps={progress.steps} /> : <p className="text-sm text-muted-foreground">{CONNECT_OFF}</p>}
          {status.host && !suspended && <ConnectAddress host={status.host} browsable={progress.browsable} here={status.host === pageHost} hold={hold} testId="connect-details-url" />}
          {error && <Notice tone="danger" role="alert">{error}</Notice>}
          {status.hosted && (
            <Part title="Location">
              <Select value={status.move_required ? "" : status.location_auto ? "auto" : status.location?.id ?? "auto"} disabled={busy !== null || suspended} onValueChange={(value) => onLocation(locationChoiceSchema.parse(value))}>
                <SelectTrigger aria-label="Location" size="sm" className="w-full"><SelectValue placeholder="Choose a location" /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="auto">Closest (automatic)</SelectItem>
                  <SelectItem value="eu">Europe</SelectItem>
                  <SelectItem value="us">United States</SelectItem>
                </SelectContent>
              </Select>
              {status.location && <p className="text-xs text-muted-foreground" data-testid="connect-location">{status.location.name}{status.location_auto ? " · chosen automatically" : ""}</p>}
              {!active && <p className="text-xs text-muted-foreground">{LOCATION_ENABLES}</p>}
            </Part>
          )}
          {active && <Connection status={status} now={now} />}
          <Transparency transparency={status.transparency} />
        </DialogBody>
        <DialogFooter className="sm:justify-between">
          <div className="flex flex-wrap gap-2">
            {active && status.host && !suspended && (
              <RotateConnect host={status.host} here={status.host === pageHost} disabled={busy !== null} rotating={busy === "rotate"} onRotate={() => void change("rotate")} />
            )}
            {(status.host || suspended || status.tunnel_error || status.certificate_error) && <ForgetConnect disabled={busy !== null} onForget={() => void change("forget")} />}
          </div>
          <Button size="sm" variant="outline" disabled={busy !== null || suspended} onClick={() => (active ? void change("disable") : onEnable())}>
            {(busy === "enable" || busy === "disable") && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
            {active ? "Disable" : "Enable"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
