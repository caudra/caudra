import { CheckIcon, LinkIcon } from "lucide-react"
import { useRef, useState } from "react"

import { InterfacePicker, useChosenInterface } from "#web/components/interface-picker"
import { QrCode } from "#web/components/qr-code"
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
import { invitationChoices, linkCommand, type Invitation } from "@/nodes/api"
import { useApp } from "@/store"
import { countdown, useNow } from "#web/lib/countdown"
import type { Qr } from "@/lib/qr"

export const PAIR_DETAIL =
  "Pick the interface the node reaches this server on. Run the command where the Caudra process to link runs, or scan its code there. The command links one node, once."
export const SHELL_HISTORY =
  "Your shell's history may keep the command you run. Its secret pairs a node until it is used or expires."
export const EXPIRED = "This invitation expired. Mint a new one to pair a node."
export const MINTING = "Minting an invitation…"

type Pairing = { kind: "minting" } | { kind: "minted"; invitation: Invitation } | { kind: "refused"; reason: string }

function CopyCommand({ url, qr }: { url: string; qr: Qr | undefined }) {
  const copied = useCopied()
  const command = linkCommand(url)
  return (
    <li className="flex flex-col items-center gap-2 rounded-md border bg-muted/30 p-2" data-testid="link-command">
      {qr && <QrCode qr={qr} label={`QR code of the invitation for ${new URL(url).host}`} />}
      <div className="flex w-full items-center gap-2">
        <code className="min-w-0 flex-1 break-all font-mono text-xs">{command}</code>
        <Button
          size="sm"
          variant="outline"
          title={copied.said ?? undefined}
          aria-label={copied.said ?? undefined}
          onClick={() => void copied.copy(command, "Command")}
          data-testid="copy-link-command"
        >
          {copied.said ? <><CheckIcon />Copied</> : "Copy"}
        </Button>
      </div>
    </li>
  )
}

function Minted({ invitation, mint }: { invitation: Invitation; mint: () => void }) {
  const remaining = invitation.expires_at - useNow()
  const choices = invitationChoices(invitation)
  const [chosen, choose] = useChosenInterface(choices)
  if (remaining <= 0) {
    return (
      <>
        <DialogBody>
          <p role="status" data-testid="invitation-expired">
            {EXPIRED}
          </p>
        </DialogBody>
        <DialogFooter>
          <Button onClick={mint} data-testid="mint-again">
            New invitation
          </Button>
        </DialogFooter>
      </>
    )
  }
  const { url, qr } = choices[chosen]
  return (
    <DialogBody className="flex min-w-0 flex-col gap-3">
      <InterfacePicker choices={choices} chosen={chosen} onChoose={choose} />
      <ul className="flex flex-col gap-2">
        <CopyCommand key={url} url={url} qr={qr} />
      </ul>
      <p className="text-sm" data-testid="invitation-expiry">
        Expires in {countdown(remaining)}
      </p>
      <p className="text-xs text-muted-foreground">{SHELL_HISTORY}</p>
    </DialogBody>
  )
}

/** Mints an invitation each time it opens, and forgets it on close. */
export function PairDialog() {
  const invite = useApp((state) => state.inviteNode)
  const refreshNodes = useApp((state) => state.refreshNodes)
  const [pairing, setPairing] = useState<Pairing | null>(null)
  /** Counts the mints asked for, so one that answers after a close or a
   * newer mint shows nowhere. */
  const minting = useRef(0)
  const mint = () => {
    const attempt = ++minting.current
    const settle = (next: Pairing) => attempt === minting.current && setPairing(next)
    setPairing({ kind: "minting" })
    invite().then(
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
      void refreshNodes()
    }
  }
  return (
    <Dialog open={pairing !== null} onOpenChange={openChange}>
      <DialogTrigger asChild>
        <Button size="sm" data-testid="pair-node">
          <LinkIcon />
          Pair a node
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Pair a node</DialogTitle>
          <DialogDescription>{PAIR_DETAIL}</DialogDescription>
        </DialogHeader>
        {pairing?.kind === "minting" && (
          <DialogBody>
            <p role="status">{MINTING}</p>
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
