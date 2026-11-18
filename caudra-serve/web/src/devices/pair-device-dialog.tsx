import { CheckIcon, QrCodeIcon } from "lucide-react"
import { useRef, useState } from "react"

import { InterfacePicker, useChosenInterface } from "#web/components/interface-picker"
import { QrCode } from "#web/components/qr-code"
import { Alert, AlertDescription } from "#web/components/ui/alert"
import { Button } from "#web/components/ui/button"
import { useCopied } from "#web/hooks/use-copied"
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "#web/components/ui/dialog"
import type { DevicePairing } from "@/devices/api"
import { countdown, useNow } from "#web/lib/countdown"
import { useApp } from "@/store"

export const PAIR_DEVICE_DETAIL =
  "Pick the interface the other device reaches this server on. Scan the code with its camera, or open the link there. The link signs in one device, once."
export const LINK_SECRET = "Whoever opens the link first signs in, so show it only to the device you pair."
export const LINK_EXPIRED = "This link expired. Make a new one to pair a device."
export const MAKING_LINK = "Making a sign-in link…"

type Pairing = { kind: "minting" } | { kind: "minted"; invitation: DevicePairing } | { kind: "refused"; reason: string }
type PairLink = DevicePairing["links"][number]

function LinkCode({ link }: { link: PairLink }) {
  const copied = useCopied()
  const address = new URL(link.url)
  const host = address.host
  return (
    <figure className="flex flex-col items-center gap-2" data-testid="pair-link">
      <QrCode qr={link.qr} label={`QR code for ${host}`} />
      <figcaption className="break-all font-mono text-xs">{address.protocol === "https:" ? address.origin : host}</figcaption>
      <Button
        size="sm"
        variant="outline"
        title={copied.said ?? undefined}
        aria-label={copied.said ?? undefined}
        onClick={() => void copied.copy(link.url, "Link")}
        data-testid="copy-pair-link"
      >
        {copied.said ? <><CheckIcon />Copied</> : "Copy link"}
      </Button>
    </figure>
  )
}

function Minted({ invitation, mint }: { invitation: DevicePairing; mint: () => void }) {
  const remaining = invitation.expires_at - useNow()
  const [chosen, choose] = useChosenInterface(invitation.links)
  if (remaining <= 0) {
    return (
      <>
        <DialogBody>
          <p role="status" data-testid="pair-link-expired">
            {LINK_EXPIRED}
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
  const link = invitation.links[chosen]
  return (
    <DialogBody className="flex min-w-0 flex-col gap-3">
      {invitation.advice && (
        <Alert data-testid="pair-advice">
          <AlertDescription>{invitation.advice}</AlertDescription>
        </Alert>
      )}
      {invitation.connect_waiting && (
        <p role="status" className="text-sm text-muted-foreground" data-testid="connect-waiting">
          {invitation.connect_waiting}
        </p>
      )}
      <InterfacePicker choices={invitation.links} chosen={chosen} onChoose={choose} />
      <LinkCode key={link.url} link={link} />
      <p className="text-sm" data-testid="pair-link-expiry">
        Expires in {countdown(remaining)}
      </p>
      <p className="text-xs text-muted-foreground">{LINK_SECRET}</p>
    </DialogBody>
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
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Pair a device</DialogTitle>
          <DialogDescription>{PAIR_DEVICE_DETAIL}</DialogDescription>
        </DialogHeader>
        {pairing?.kind === "minting" && (
          <DialogBody>
            <p role="status">{MAKING_LINK}</p>
          </DialogBody>
        )}
        {pairing?.kind === "refused" && (
          <>
            <DialogBody>
              <p role="alert" className="text-sm text-destructive" data-testid="pair-error">
                {pairing.reason}
              </p>
            </DialogBody>
            <DialogFooter>
              <Button variant="outline" onClick={mint}>
                Try again
              </Button>
            </DialogFooter>
          </>
        )}
        {pairing?.kind === "minted" && <Minted invitation={pairing.invitation} mint={mint} />}
      </DialogContent>
    </Dialog>
  )
}
