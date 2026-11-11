import { QrCodeIcon } from "lucide-react"
import { useRef, useState } from "react"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog"
import type { DevicePairing } from "@/devices/api"
import { copyText } from "@/lib/clipboard"
import { countdown, useNow } from "@/lib/countdown"
import { useApp } from "@/store"

export const PAIR_DEVICE_DETAIL =
  "Scan a code with the other device's camera, or open its link there. A link signs in one device, once."
export const LINK_SECRET = "Whoever opens a link first signs in, so show it only to the device you pair."
export const LINK_EXPIRED = "This link expired. Make a new one to pair a device."
export const MAKING_LINK = "Making a sign-in link…"
/** Light modules around the code, which scanners need to find it. */
const QUIET_ZONE = 4

type Pairing = { kind: "minting" } | { kind: "minted"; invitation: DevicePairing } | { kind: "refused"; reason: string }
type PairLink = DevicePairing["links"][number]

/** Dark on light whatever the theme, since some scanners read no inverted code. */
function QrCode({ qr, label }: { qr: PairLink["qr"]; label: string }) {
  const side = qr.size + 2 * QUIET_ZONE
  return (
    <svg
      viewBox={`${-QUIET_ZONE} ${-QUIET_ZONE} ${side} ${side}`}
      shapeRendering="crispEdges"
      role="img"
      aria-label={label}
      className="size-50 rounded-md"
      data-testid="pair-qr"
    >
      <rect x={-QUIET_ZONE} y={-QUIET_ZONE} width={side} height={side} fill="#fff" />
      <path d={qr.path} fill="#000" />
    </svg>
  )
}

function LinkCode({ link }: { link: PairLink }) {
  const [copied, setCopied] = useState(false)
  const host = new URL(link.url).host
  return (
    <figure className="flex flex-col items-center gap-2" data-testid="pair-link">
      <QrCode qr={link.qr} label={`QR code for ${host}`} />
      <figcaption className="font-mono text-xs">{host}</figcaption>
      <Button
        size="sm"
        variant="outline"
        onClick={() =>
          void copyText(link.url).then(
            () => setCopied(true),
            () => setCopied(false)
          )
        }
        data-testid="copy-pair-link"
      >
        {copied ? "Copied" : "Copy link"}
      </Button>
    </figure>
  )
}

function Minted({ invitation, mint }: { invitation: DevicePairing; mint: () => void }) {
  const remaining = invitation.expires_at - useNow()
  if (remaining <= 0) {
    return (
      <div className="flex flex-col items-start gap-2">
        <p role="status" data-testid="pair-link-expired">
          {LINK_EXPIRED}
        </p>
        <Button size="sm" onClick={mint} data-testid="mint-again">
          New link
        </Button>
      </div>
    )
  }
  return (
    <div className="flex min-w-0 flex-col gap-3">
      <div className="grid justify-items-center gap-4 sm:grid-cols-2">
        {invitation.links.map((link) => (
          <LinkCode key={link.url} link={link} />
        ))}
      </div>
      <p className="text-sm" data-testid="pair-link-expiry">
        Expires in {countdown(remaining)}
      </p>
      <p className="text-xs text-muted-foreground">{LINK_SECRET}</p>
    </div>
  )
}

/** Mints a sign-in code each time it opens, and forgets it on close. */
export function PairDeviceDialog() {
  const pair = useApp((state) => state.pairDevice)
  const refreshDevices = useApp((state) => state.refreshDevices)
  const [pairing, setPairing] = useState<Pairing | null>(null)
  /** Counts the mints asked for, so one that answers after a close or a
   * newer mint shows nowhere. */
  const minting = useRef(0)
  const mint = () => {
    const attempt = ++minting.current
    const settle = (next: Pairing) => attempt === minting.current && setPairing(next)
    setPairing({ kind: "minting" })
    pair().then(
      (invitation) => settle({ kind: "minted", invitation }),
      (error: unknown) => settle({ kind: "refused", reason: error instanceof Error ? error.message : String(error) })
    )
  }
  const openChange = (open: boolean) => {
    if (open) {
      mint()
    } else {
      minting.current++
      setPairing(null)
      void refreshDevices()
    }
  }
  return (
    <Dialog open={pairing !== null} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button variant="outline" data-testid="pair-device">
          <QrCodeIcon />
          Pair a device
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>Pair a device</DialogTitle>
          <DialogDescription>{PAIR_DEVICE_DETAIL}</DialogDescription>
        </DialogHeader>
        {pairing?.kind === "minting" && <p role="status">{MAKING_LINK}</p>}
        {pairing?.kind === "refused" && (
          <p role="alert" className="text-sm text-destructive" data-testid="pair-error">
            {pairing.reason}
          </p>
        )}
        {pairing?.kind === "minted" && <Minted invitation={pairing.invitation} mint={mint} />}
        {pairing?.kind === "refused" && (
          <DialogFooter>
            <Button variant="outline" onClick={mint}>
              Try again
            </Button>
          </DialogFooter>
        )}
      </DialogContent>
    </Dialog>
  )
}
