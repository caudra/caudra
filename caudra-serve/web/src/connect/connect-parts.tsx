import { useId, type ComponentProps } from "react"
import { CloudOffIcon, ExternalLinkIcon, FlaskConicalIcon, GlobeIcon, LoaderCircleIcon, LockIcon, OctagonXIcon, TriangleAlertIcon, type LucideIcon } from "lucide-react"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { CopyButton, ValueBox } from "#web/components/surfaces/copy-value"
import { ExternalLink, Notice, OPENS_IN_NEW_TAB } from "#web/components/surfaces/notice"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { FLOODED_LOG, FOREIGN_CERTIFICATE, LOG_ENTRY_LABEL, MORE_FOREIGN, ROTATE_CONNECT, ROTATE_HERE, ROTATE_LABEL, ROTATING_LABEL, TRUST_MODEL_LABEL, TRUST_MODEL_URL, type ConnectStatus } from "@/connect/api"
import type { ConnectPhase } from "@/connect/progress"

export const FORGET_CONNECT = "This disconnects the device and queues revocation of its public address. If the relay is unreachable, caudra serve retries later, even while connect is off."
export const THIS_PAGE = "This page"
export const WAITING_FOR_CERTIFICATE = "Browsers can open this address once its certificate arrives."
export const WAITING_FOR_TUNNEL = "Browsers can open this address once connect is online again."
export const FOREIGN_HOLD = "Check the certificate warning before you open or share this address."
export const COPY_ADDRESS = "Copy address"
const HTTPS = "https://"

const PHASE_ICONS: Record<ConnectPhase, LucideIcon> = {
  loading: LoaderCircleIcon,
  unavailable: FlaskConicalIcon,
  off: CloudOffIcon,
  suspended: OctagonXIcon,
  starting: LoaderCircleIcon,
  online: GlobeIcon,
  error: TriangleAlertIcon,
}
const PHASE_TONES: Record<ConnectPhase, PillTone> = {
  loading: "muted",
  unavailable: "muted",
  off: "muted",
  suspended: "error",
  starting: "busy",
  online: "ok",
  error: "error",
}
const SPINNING: ReadonlySet<ConnectPhase> = new Set(["loading", "starting"])

export function moment(milliseconds: number): string {
  return new Date(milliseconds).toLocaleString()
}

/** The phase's icon and label. Online has a live dot, and the label fades in as it changes. */
export function PhaseBadge({ phase, label, ...props }: { phase: ConnectPhase; label: string } & ComponentProps<typeof StatusPill>) {
  return <StatusPill tone={PHASE_TONES[phase]} icon={PHASE_ICONS[phase]} live={phase === "online"} spin={SPINNING.has(phase)} label={label} {...props} />
}

/** The public address: a link that opens it in a new tab once browsers can, else plain text that says why not. */
export function ConnectAddress({ host, browsable, here, hold, testId = "connect-url" }: { host: string; browsable: boolean; here: boolean; hold: string | null; testId?: string }) {
  const described = useId()
  const url = `${HTTPS}${host}`
  return (
    <div className="flex flex-col gap-1 animate-in fade-in-0 duration-200 motion-reduce:animate-none">
      <ValueBox icon={browsable ? LockIcon : GlobeIcon} tone={browsable ? "ok" : "muted"}>
        {browsable ? (
          <a
            className="group flex min-w-0 flex-1 items-center gap-1.5 font-mono text-xs hover:underline hover:underline-offset-2"
            href={url}
            target="_blank"
            rel="noreferrer"
            title={OPENS_IN_NEW_TAB}
            aria-describedby={described}
          >
            <span className="min-w-0 break-all" data-testid={testId}>{url}</span>
            <ExternalLinkIcon aria-hidden className="size-3 shrink-0 opacity-60 transition-opacity group-hover:opacity-100" />
            <span id={described} hidden>{OPENS_IN_NEW_TAB}</span>
          </a>
        ) : (
          <span className="min-w-0 flex-1 font-mono text-xs break-all text-muted-foreground" data-testid={testId}>{url}</span>
        )}
        {here && <Badge variant="outline" className="shrink-0">{THIS_PAGE}</Badge>}
        {hold !== FOREIGN_HOLD && <CopyButton text={url} what="Address" label={COPY_ADDRESS} testId="copy-connect-url" />}
      </ValueBox>
      {hold && <p className="text-xs text-muted-foreground" data-testid="connect-url-hold">{hold}</p>}
    </div>
  )
}

/** Warnings from the Certificate Transparency watch: a flooded log, each foreign certificate, and how many more it left out. */
export function TransparencyWarnings({ transparency }: { transparency: ConnectStatus["transparency"] }) {
  const { overflow, foreign, omitted } = transparency
  return (
    <>
      {overflow !== null && (
        <Notice tone="danger" role="alert" data-testid="connect-flooded-log">
          <p>{FLOODED_LOG} It lists {overflow} certificates, so each check reads only the newest.</p>
          <p><ExternalLink href={TRUST_MODEL_URL}>{TRUST_MODEL_LABEL}</ExternalLink></p>
        </Notice>
      )}
      {foreign.map((certificate) => (
        <Notice key={`${certificate.issuer}/${certificate.serial}`} tone="danger" role="alert" data-testid="connect-foreign-certificate">
          <p>{FOREIGN_CERTIFICATE}</p>
          <p className="break-all">Serial {certificate.serial}, issued by {certificate.issuer}, valid from {moment(certificate.not_before)} until {moment(certificate.not_after)}.</p>
          <p className="flex gap-3">
            {certificate.link.startsWith(HTTPS) && <ExternalLink href={certificate.link}>{LOG_ENTRY_LABEL}</ExternalLink>}
            <ExternalLink href={TRUST_MODEL_URL}>{TRUST_MODEL_LABEL}</ExternalLink>
          </p>
        </Notice>
      ))}
      {omitted > 0 && <Notice tone="danger" role="alert" data-testid="connect-omitted-foreign">{omitted} {MORE_FOREIGN}</Notice>}
    </>
  )
}

export function ForgetConnect({ disabled, onForget }: { disabled: boolean; onForget: () => void }) {
  return (
    <ConfirmAction title="Forget caudra connect?" detail={FORGET_CONNECT} confirm="Forget" onConfirm={onForget} testId="confirm-forget-connect">
      <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" disabled={disabled}>Forget</Button>
    </ConfirmAction>
  )
}

export function RotateConnect({ host, here, disabled, rotating, onRotate }: { host: string; here: boolean; disabled: boolean; rotating: boolean; onRotate: () => void }) {
  return (
    <ConfirmAction
      title="Rotate the caudra connect address?"
      detail={<>Current address: {HTTPS}{host}. {ROTATE_CONNECT}{here && <> {ROTATE_HERE}</>}</>}
      confirm="Rotate"
      onConfirm={onRotate}
      destructive={false}
      testId="confirm-rotate-connect"
    >
      <Button size="sm" variant="outline" disabled={disabled}>
        {rotating && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
        {rotating ? ROTATING_LABEL : ROTATE_LABEL}
      </Button>
    </ConfirmAction>
  )
}
