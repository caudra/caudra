import { useId, type ComponentProps, type ReactNode } from "react"
import { cn } from "cn"
import { CheckIcon, CircleAlertIcon, CloudOffIcon, CopyIcon, ExternalLinkIcon, FlaskConicalIcon, GlobeIcon, InfoIcon, LoaderCircleIcon, LockIcon, OctagonXIcon, TriangleAlertIcon, type LucideIcon } from "lucide-react"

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
import { useCopied } from "#web/hooks/use-copied"
import { FLOODED_LOG, FOREIGN_CERTIFICATE, LOG_ENTRY_LABEL, MORE_FOREIGN, ROTATE_CONNECT, ROTATE_HERE, ROTATE_LABEL, ROTATING_LABEL, TRUST_MODEL_LABEL, TRUST_MODEL_URL, type ConnectStatus } from "@/connect/api"
import type { ConnectPhase } from "@/connect/progress"

export const FORGET_CONNECT = "This disconnects the device and queues revocation of its public address. If the relay is unreachable, caudra serve retries later, even while connect is off."
export const OPENS_IN_NEW_TAB = "Opens in a new tab"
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
const PHASE_TONES: Partial<Record<ConnectPhase, string>> = {
  starting: "border-primary/20 bg-primary/10 text-primary",
  online: "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-400",
}
const SPINNING: ReadonlySet<ConnectPhase> = new Set(["loading", "starting"])

export function moment(milliseconds: number): string {
  return new Date(milliseconds).toLocaleString()
}

/** The phase's icon and label. Online has a live dot, and the label fades in as it changes. */
export function PhaseBadge({ phase, label, ...props }: { phase: ConnectPhase; label: string } & ComponentProps<typeof Badge>) {
  const Icon = PHASE_ICONS[phase]
  const failed = phase === "error" || phase === "suspended"
  return (
    <Badge variant={failed ? "destructive" : "secondary"} className={cn("h-6 gap-1.5 px-2.5 transition-colors duration-300", PHASE_TONES[phase])} {...props}>
      {phase === "online" ? (
        <span aria-hidden className="relative flex size-2">
          <span className="absolute inline-flex size-full animate-ping rounded-full bg-emerald-500 opacity-60 motion-reduce:hidden" />
          <span className="relative inline-flex size-2 rounded-full bg-emerald-500" />
        </span>
      ) : (
        <Icon aria-hidden className={cn(SPINNING.has(phase) && "animate-spin motion-reduce:animate-none")} />
      )}
      <span key={label} className="animate-in fade-in-0 duration-200 motion-reduce:animate-none">{label}</span>
    </Badge>
  )
}

const NOTICE_TONES = {
  danger: { icon: TriangleAlertIcon, box: "border-destructive/30 bg-destructive/5", text: "text-destructive" },
  warning: { icon: CircleAlertIcon, box: "border-amber-500/30 bg-amber-500/5", text: "text-amber-700 dark:text-amber-400" },
  info: { icon: InfoIcon, box: "bg-muted/40", text: "text-muted-foreground" },
} as const

/** A boxed line of text with an icon for how much it matters. */
export function Notice({ tone, children, ...props }: { tone: keyof typeof NOTICE_TONES; children: ReactNode } & ComponentProps<"div">) {
  const { icon: Icon, box, text } = NOTICE_TONES[tone]
  return (
    <div className={cn("flex gap-2 rounded-lg border px-2.5 py-2 text-xs animate-in fade-in-0 slide-in-from-top-1 duration-200 motion-reduce:animate-none", box, text)}>
      <Icon aria-hidden className="mt-px size-3.5 shrink-0" />
      <div className="flex min-w-0 flex-1 flex-col gap-1 break-words" {...props}>{children}</div>
    </div>
  )
}

/** A link that opens in a new tab, marked with an icon. */
export function ExternalLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a className="inline-flex items-center gap-1 underline underline-offset-2 hover:no-underline" href={href} target="_blank" rel="noreferrer" title={OPENS_IN_NEW_TAB}>
      {children}
      <ExternalLinkIcon aria-hidden className="size-3 shrink-0" />
    </a>
  )
}

/** The public address: a link that opens it in a new tab once browsers can, else plain text that says why not. */
export function ConnectAddress({ host, browsable, here, hold, testId = "connect-url" }: { host: string; browsable: boolean; here: boolean; hold: string | null; testId?: string }) {
  const copied = useCopied()
  const described = useId()
  const url = `${HTTPS}${host}`
  const Icon = browsable ? LockIcon : GlobeIcon
  return (
    <div className="flex flex-col gap-1 animate-in fade-in-0 duration-200 motion-reduce:animate-none">
      <div className={cn("flex items-center gap-2 rounded-lg border px-2.5 py-1.5 transition-colors duration-300", browsable ? "border-emerald-500/30 bg-emerald-500/5" : "bg-muted/40")}>
        <Icon aria-hidden className={cn("size-3.5 shrink-0", browsable ? "text-emerald-600 dark:text-emerald-400" : "text-muted-foreground")} />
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
        {hold !== FOREIGN_HOLD && (
          <Button
            size="icon-xs"
            variant="ghost"
            className="shrink-0"
            aria-label={copied.said ?? COPY_ADDRESS}
            title={copied.said ?? COPY_ADDRESS}
            onClick={() => void copied.copy(url, "Address")}
            data-testid="copy-connect-url"
          >
            {copied.said ? <CheckIcon key="copied" className="animate-in zoom-in-75 duration-200 motion-reduce:animate-none" /> : <CopyIcon />}
          </Button>
        )}
      </div>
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
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" disabled={disabled}>Forget</Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Forget caudra connect?</AlertDialogTitle>
          <AlertDialogDescription>{FORGET_CONNECT}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={onForget} data-testid="confirm-forget-connect">Forget</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

export function RotateConnect({ host, here, disabled, rotating, onRotate }: { host: string; here: boolean; disabled: boolean; rotating: boolean; onRotate: () => void }) {
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button size="sm" variant="outline" disabled={disabled}>
          {rotating && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {rotating ? ROTATING_LABEL : ROTATE_LABEL}
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Rotate the caudra connect address?</AlertDialogTitle>
          <AlertDialogDescription>Current address: {HTTPS}{host}. {ROTATE_CONNECT}{here && <> {ROTATE_HERE}</>}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction onClick={onRotate} data-testid="confirm-rotate-connect">Rotate</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
