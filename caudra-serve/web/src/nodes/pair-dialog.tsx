import { LinkIcon } from "lucide-react"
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
import { linkCommand, type Invitation } from "@/nodes/api"
import { useApp } from "@/store"
import { copyText } from "@/lib/clipboard"
import { countdown, useNow } from "@/lib/countdown"

export const PAIR_DETAIL =
  "Run one of these commands where the Caudra process to link runs. A command links one node, once."
export const SHELL_HISTORY =
  "Your shell's history may keep the command you run. Its secret pairs a node until it is used or expires."
export const EXPIRED = "This invitation expired. Mint a new one to pair a node."
export const MINTING = "Minting an invitation…"

type Pairing = { kind: "minting" } | { kind: "minted"; invitation: Invitation } | { kind: "refused"; reason: string }

function CopyCommand({ command }: { command: string }) {
  const [copied, setCopied] = useState(false)
  return (
    <li className="flex items-center gap-2 rounded-md border bg-muted/30 p-2" data-testid="link-command">
      <code className="min-w-0 flex-1 break-all font-mono text-xs">{command}</code>
      <Button
        size="sm"
        variant="outline"
        onClick={() =>
          void copyText(command).then(
            () => setCopied(true),
            () => setCopied(false)
          )
        }
        data-testid="copy-link-command"
      >
        {copied ? "Copied" : "Copy"}
      </Button>
    </li>
  )
}

function Minted({ invitation, mint }: { invitation: Invitation; mint: () => void }) {
  const now = useNow()
  const remaining = invitation.expires_at - now
  if (remaining <= 0) {
    return (
      <div className="flex flex-col items-start gap-2">
        <p role="status" data-testid="invitation-expired">
          {EXPIRED}
        </p>
        <Button size="sm" onClick={mint} data-testid="mint-again">
          New invitation
        </Button>
      </div>
    )
  }
  return (
    <div className="flex min-w-0 flex-col gap-3">
      <ul className="flex flex-col gap-2">
        {invitation.urls.map((url) => (
          <CopyCommand key={url} command={linkCommand(url)} />
        ))}
      </ul>
      <p className="text-sm" data-testid="invitation-expiry">
        Expires in {countdown(remaining)}
      </p>
      <p className="text-xs text-muted-foreground">{SHELL_HISTORY}</p>
    </div>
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
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>Pair a node</DialogTitle>
          <DialogDescription>{PAIR_DETAIL}</DialogDescription>
        </DialogHeader>
        {pairing?.kind === "minting" && <p role="status">{MINTING}</p>}
        {pairing?.kind === "refused" && (
          <p role="alert" className="text-sm text-destructive" data-testid="pair-error">
            {pairing.reason}
          </p>
        )}
        {pairing?.kind === "minted" && <Minted invitation={pairing.invitation} mint={mint} />}
        <DialogFooter>
          {pairing?.kind === "refused" && (
            <Button variant="outline" onClick={mint}>
              Try again
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
