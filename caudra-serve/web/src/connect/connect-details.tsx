import { LoaderCircleIcon } from "lucide-react"

import { DangerZone } from "#web/components/surfaces/confirm-action"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { ExternalLink, Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader } from "#web/components/ui/dialog"
import { DialogHelpTitle } from "#web/docs/help-button"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { ConnectAddress, ForgetConnect, moment, PhaseBadge, RotateConnect } from "#web/connect/connect-parts"
import { ConnectSteps } from "#web/connect/connect-steps"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { CAP_NOTICE, DIRECT_MISSING, directAddresses, HTTP3_STATES, KNOWN_NETWORKS, peersText, LAST_CHECK, locationChoiceSchema, TRANSPARENCY_CHECKED, TRANSPARENCY_UNKNOWN, TRUST_MODEL_LABEL, TRUST_MODEL_URL, TUNNEL_TRANSPORTS, type ConnectStatus, type LocationChoice } from "@/connect/api"
import type { ConnectPhase, ConnectProgress } from "@/connect/progress"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

export const CONNECT_SUMMARY = "A public HTTPS address for this server, through a relay."
export const CONNECT_OFF = "Enable connect to register with the relay and get a public HTTPS address."
export const LOCATION_ENABLES = "Choosing a location also enables connect."
export const NOT_ISSUED = "Not issued yet"

function certificateText(validUntil: number | null, now: number): string {
  if (validUntil === null) return NOT_ISSUED
  return validUntil > now ? `Valid until ${moment(validUntil)}` : `Expired ${moment(validUntil)}`
}

function Connection({ status, now }: { status: ConnectStatus; now: number }) {
  const capped = status.client_networks_capped_until !== null && status.client_networks_capped_until > now
  return (
    <DetailSection title="Connection">
      <DetailList>
        {status.tunnel_transport && <DetailRow name="Tunnel" testId="connect-tunnel">{TUNNEL_TRANSPORTS[status.tunnel_transport]}</DetailRow>}
        {status.http3 && <DetailRow name="HTTP/3" testId="connect-http3">{HTTP3_STATES[status.http3]}</DetailRow>}
        <DetailRow name="Direct connections" testId="connect-direct">
          <span className="flex flex-col">
            <span data-testid="connect-direct-addresses">{directAddresses(status)}</span>
            {status.direct && status.direct_missing.map((missing) => (
              <span key={missing} className="text-muted-foreground" data-testid="connect-direct-missing">{DIRECT_MISSING[missing]}</span>
            ))}
            {status.direct && status.peers && <span data-testid="connect-direct-peers">{peersText(status.peers)}</span>}
          </span>
        </DetailRow>
        <DetailRow name="Certificate" testId="connect-certificate">{certificateText(status.certificate_valid_until, now)}</DetailRow>
        {status.relay && <DetailRow name="Relay">{status.relay}</DetailRow>}
      </DetailList>
      {capped && (
        <Notice tone="warning" data-testid="connect-cap">
          {CAP_NOTICE} {moment(status.client_networks_capped_until!)}. {KNOWN_NETWORKS}
        </Notice>
      )}
    </DetailSection>
  )
}

/** When the Certificate Transparency watch last checked this device's names, or that the state is unknown. */
function Transparency({ transparency: { checked_at: checkedAt, error } }: { transparency: ConnectStatus["transparency"] }) {
  return (
    <DetailSection title="Certificate Transparency">
      {error !== null && (
        <p className="text-xs text-muted-foreground" data-testid="connect-transparency">
          {TRANSPARENCY_UNKNOWN} {error}.{checkedAt !== null && <> {LAST_CHECK} {moment(checkedAt)}.</>}
        </p>
      )}
      {error === null && checkedAt !== null && <p className="text-xs text-muted-foreground" data-testid="connect-transparency">{TRANSPARENCY_CHECKED} {moment(checkedAt)}.</p>}
      <p className="text-xs"><ExternalLink href={TRUST_MODEL_URL}>{TRUST_MODEL_LABEL}</ExternalLink></p>
    </DetailSection>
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
            <DialogHelpTitle topic="connect">{CONNECT_INTERFACE}</DialogHelpTitle>
            <PhaseBadge phase={phase} label={label} />
          </div>
          <DialogDescription>{CONNECT_SUMMARY}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-5">
          {progress.steps.length > 0 ? <ConnectSteps steps={progress.steps} /> : <p className="text-sm text-muted-foreground">{CONNECT_OFF}</p>}
          {status.host && !suspended && <ConnectAddress host={status.host} browsable={progress.browsable} here={status.host === pageHost} hold={hold} testId="connect-details-url" />}
          {error && <Notice tone="danger" role="alert">{error}</Notice>}
          {status.hosted && (
            <DetailSection title="Location">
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
            </DetailSection>
          )}
          {active && <Connection status={status} now={now} />}
          <Transparency transparency={status.transparency} />
        </DialogBody>
        <DangerZone
          aside={
            <Button size="sm" variant="outline" disabled={busy !== null || suspended} onClick={() => (active ? void change("disable") : onEnable())}>
              {(busy === "enable" || busy === "disable") && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
              {active ? "Disable" : "Enable"}
            </Button>
          }
        >
          {active && status.host && !suspended && (
            <RotateConnect host={status.host} here={status.host === pageHost} disabled={busy !== null} rotating={busy === "rotate"} onRotate={() => void change("rotate")} />
          )}
          {(status.host || suspended || status.tunnel_error || status.certificate_error) && <ForgetConnect disabled={busy !== null} onForget={() => void change("forget")} />}
        </DangerZone>
      </DialogContent>
    </Dialog>
  )
}
