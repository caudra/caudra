import { LinkIcon, LoaderCircleIcon, TerminalIcon } from "lucide-react"
import { useRef, useState } from "react"

import { InterfacePicker, useChosenInterface } from "#web/components/interface-picker"
import { QrCode } from "#web/components/qr-code"
import { CopyValue } from "#web/components/surfaces/copy-value"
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
import { invitationChoices, linkCommand, type Invitation } from "@/nodes/api"
import { useApp } from "@/store"
import { useNow } from "#web/lib/countdown"
import type { Qr } from "@/lib/qr"

export const PAIR_DETAIL = "Run the command where the Caudra process to link runs, or scan the code there. It links one node, once."
export const COPY_COMMAND = "Copy command"
export const SHELL_HISTORY =
  "Your shell's history may keep the command you run. Its secret pairs a node until it is used or expires."
export const EXPIRED = "This invitation expired. Mint a new one to pair a node."
export const MINTING = "Minting an invitation…"

type Pairing = { kind: "minting" } | { kind: "minted"; invitation: Invitation } | { kind: "refused"; reason: string }

function CopyCommand({ url, qr }: { url: string; qr: Qr | undefined }) {
  return (
    <div className="flex flex-col items-center gap-3" data-testid="link-command">
      {qr && <QrCode qr={qr} label={`QR code of the invitation for ${new URL(url).host}`} />}
      <div className="w-full">
        <CopyValue value={linkCommand(url)} what="Command" label={COPY_COMMAND} icon={TerminalIcon} copyTestId="copy-link-command" />
      </div>
    </div>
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
      <CopyCommand key={url} url={url} qr={qr} />
      <div className="flex justify-center"><Expiry remaining={remaining} testId="invitation-expiry" /></div>
      <Notice tone="info">{SHELL_HISTORY}</Notice>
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
          <DialogHelpTitle topic="pair-node">Pair a node</DialogHelpTitle>
          <DialogDescription>{PAIR_DETAIL}</DialogDescription>
        </DialogHeader>
        {pairing?.kind === "minting" && (
          <DialogBody>
            <p role="status" className="flex items-center gap-2 text-muted-foreground">
              <LoaderCircleIcon aria-hidden className="size-4 animate-spin motion-reduce:animate-none" />
              {MINTING}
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
      </DialogContent>
    </Dialog>
  )
}
