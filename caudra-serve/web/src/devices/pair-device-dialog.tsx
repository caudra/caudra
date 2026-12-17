import { CircleCheckIcon, LinkIcon, LoaderCircleIcon, QrCodeIcon } from "lucide-react"
import { useEffect, useRef, useState } from "react"

import { InterfacePicker, useChosenInterface } from "#web/components/interface-picker"
import { QrCode } from "#web/components/qr-code"
import { CopyButton, ValueBox } from "#web/components/surfaces/copy-value"
import { Expiry } from "#web/components/surfaces/expiry"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTrigger,
} from "#web/components/ui/dialog"
import { DialogHelpTitle } from "#web/docs/help-button"
import type { DevicePairing, PairingOutcome } from "@/devices/api"
import { useNow } from "#web/lib/countdown"
import { useApp } from "@/store"
import { SignedOut } from "@/store/shell"

export const PAIR_DEVICE_DETAIL = "Scan the code with the other device, or open the link there. It signs in one device, once."
export const LINK_SECRET = "Whoever opens the link first signs in, so show it only to the device you pair."
export const COPY_LINK = "Copy link"
export const LINK_EXPIRED = "This link expired. Make a new one to pair a device."
export const MAKING_LINK = "Making a sign-in link…"
export const LINK_CANCELLED = "Signing out every device spent this link. Make a new one to pair a device."
export const WATCH_RETRY_FIRST_MS = 1000
export const WATCH_RETRY_MAX_MS = 15000

export function signedInText(label: string, address: string): string {
  return `${label} signed in from ${address}.`
}

type Pairing =
  | { kind: "minting" }
  | { kind: "minted"; invitation: DevicePairing }
  | { kind: "paired"; label: string; address: string }
  | { kind: "expired" }
  | { kind: "cancelled" }
  | { kind: "refused"; reason: string }
type PairLink = DevicePairing["links"][number]
type WatchPairing = (pairing: string, signal: AbortSignal) => Promise<PairingOutcome | null>

function pause(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, ms)
    signal.addEventListener("abort", () => {
      clearTimeout(timer)
      resolve()
    })
  })
}

/** Asks what became of `pairing` until it settles, backing off while the
 * server is out of reach, and gives up once the browser is signed out or
 * the server forgot the code. */
async function follow(watch: WatchPairing, pairing: string, signal: AbortSignal): Promise<Pairing | null> {
  let retryMs = WATCH_RETRY_FIRST_MS
  while (!signal.aborted) {
    let outcome: PairingOutcome | null
    try {
      outcome = await watch(pairing, signal)
    } catch (error) {
      if (error instanceof SignedOut) return null
      await pause(retryMs, signal)
      retryMs = Math.min(retryMs * 2, WATCH_RETRY_MAX_MS)
      continue
    }
    if (outcome === null) return null
    retryMs = WATCH_RETRY_FIRST_MS
    switch (outcome.state) {
      case "pending":
        continue
      case "signed_in":
        return { kind: "paired", label: outcome.label, address: outcome.address }
      case "expired":
      case "cancelled":
        return { kind: outcome.state }
    }
  }
  return null
}

function NewLink({ text, testId, mint }: { text: string; testId: string; mint: () => void }) {
  return (
    <>
      <DialogBody>
        <p role="status" data-testid={testId}>
          {text}
        </p>
      </DialogBody>
      <DialogFooter>
        <Button onClick={mint} data-testid="mint-again">
          New link
        </Button>
      </DialogFooter>
    </>
  )
}

function LinkCode({ link }: { link: PairLink }) {
  const address = new URL(link.url)
  const host = address.host
  return (
    <figure className="flex flex-col items-center gap-3" data-testid="pair-link">
      <QrCode qr={link.qr} label={`QR code for ${host}`} />
      <ValueBox icon={LinkIcon} className="w-full">
        <figcaption className="min-w-0 flex-1 font-mono text-xs break-all">{address.protocol === "https:" ? address.origin : host}</figcaption>
        <CopyButton text={link.url} what="Link" label={COPY_LINK} testId="copy-pair-link" />
      </ValueBox>
    </figure>
  )
}

function Minted({ invitation, mint }: { invitation: DevicePairing; mint: () => void }) {
  const remaining = invitation.expires_at - useNow()
  const [chosen, choose] = useChosenInterface(invitation.links)
  if (remaining <= 0) {
    return <NewLink text={LINK_EXPIRED} testId="pair-link-expired" mint={mint} />
  }
  const link = invitation.links[chosen]
  return (
    <DialogBody className="flex min-w-0 flex-col gap-3">
      {invitation.advice && <Notice tone="warning" data-testid="pair-advice">{invitation.advice}</Notice>}
      {invitation.connect_waiting && <Notice tone="info" role="status" data-testid="connect-waiting">{invitation.connect_waiting}</Notice>}
      <InterfacePicker choices={invitation.links} chosen={chosen} onChoose={choose} />
      <LinkCode key={link.url} link={link} />
      <div className="flex justify-center"><Expiry remaining={remaining} testId="pair-link-expiry" /></div>
      <Notice tone="info">{LINK_SECRET}</Notice>
    </DialogBody>
  )
}

/** Mints a sign-in code each time it opens, and forgets it on close. */
export function PairDeviceDialog() {
  const pair = useApp((state) => state.pairDevice)
  const watchPairing = useApp((state) => state.watchPairing)
  const refreshDevices = useApp((state) => state.refreshDevices)
  const [pairing, setPairing] = useState<Pairing | null>(null)
  /** Counts the mints asked for, so one that answers after a close or a
   * newer mint shows nowhere. */
  const minting = useRef(0)
  /** Stops asking what became of the code shown last. */
  const watching = useRef<AbortController | null>(null)
  useEffect(() => () => watching.current?.abort(), [])
  const forget = () => {
    minting.current++
    watching.current?.abort()
  }
  const mint = () => {
    forget()
    const attempt = minting.current
    const watch = new AbortController()
    watching.current = watch
    const settle = (next: Pairing) => attempt === minting.current && setPairing(next)
    setPairing({ kind: "minting" })
    pair().then(
      (invitation) => {
        settle({ kind: "minted", invitation })
        if (invitation.pairing === undefined) return
        void follow(watchPairing, invitation.pairing, watch.signal).then((settled) => {
          if (settled === null || watch.signal.aborted) return
          settle(settled)
          if (settled.kind === "paired") void refreshDevices()
        })
      },
      (error: unknown) => settle({ kind: "refused", reason: error instanceof Error ? error.message : String(error) })
    )
  }
  const openChange = (open: boolean) => {
    if (open) {
      mint()
    } else {
      forget()
      setPairing(null)
      void refreshDevices()
    }
  }
  return (
    <Dialog open={pairing !== null} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button size="sm" data-testid="pair-device">
          <QrCodeIcon />
          Pair a device
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogHelpTitle topic="pair-device">Pair a device</DialogHelpTitle>
          <DialogDescription>{PAIR_DEVICE_DETAIL}</DialogDescription>
        </DialogHeader>
        {pairing?.kind === "minting" && (
          <DialogBody>
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <LoaderCircleIcon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
              {MAKING_LINK}
            </p>
          </DialogBody>
        )}
        {pairing?.kind === "refused" && (
          <>
            <DialogBody>
              <Notice tone="danger" role="alert" data-testid="pair-error">{pairing.reason}</Notice>
            </DialogBody>
            <DialogFooter>
              <Button variant="outline" onClick={mint}>
                Try again
              </Button>
            </DialogFooter>
          </>
        )}
        {pairing?.kind === "minted" && <Minted invitation={pairing.invitation} mint={mint} />}
        {pairing?.kind === "expired" && <NewLink text={LINK_EXPIRED} testId="pair-link-expired" mint={mint} />}
        {pairing?.kind === "cancelled" && <NewLink text={LINK_CANCELLED} testId="pair-link-cancelled" mint={mint} />}
        {pairing?.kind === "paired" && (
          <>
            <DialogBody>
              <p role="status" className="flex items-center gap-2 animate-in fade-in-0 zoom-in-95 duration-200 motion-reduce:animate-none" data-testid="pair-signed-in">
                <CircleCheckIcon aria-hidden className="size-5 shrink-0 text-emerald-600 dark:text-emerald-400" />
                {signedInText(pairing.label, pairing.address)}
              </p>
            </DialogBody>
            <DialogFooter>
              <Button variant="outline" onClick={mint} data-testid="pair-another">
                Pair another
              </Button>
              <Button onClick={() => openChange(false)} data-testid="pair-done">
                Done
              </Button>
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}
