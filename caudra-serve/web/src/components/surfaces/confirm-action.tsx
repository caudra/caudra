import type { ReactNode } from "react"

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
import { DialogFooter } from "#web/components/ui/dialog"

export interface ConfirmActionProps {
  title: string
  detail: ReactNode
  confirm: string
  onConfirm: () => void
  destructive?: boolean
  testId?: string
  /** The button that asks, when nothing else opens the confirmation through `open`. */
  children?: ReactNode
  open?: boolean
  onOpenChange?: (open: boolean) => void
  onCloseAutoFocus?: (event: Event) => void
}

/** Asks before an action that cannot be taken back. */
export function ConfirmAction({ title, detail, confirm, onConfirm, destructive = true, testId, children, open, onOpenChange, onCloseAutoFocus }: ConfirmActionProps) {
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      {children && <AlertDialogTrigger asChild>{children}</AlertDialogTrigger>}
      <AlertDialogContent onCloseAutoFocus={onCloseAutoFocus}>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{detail}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant={destructive ? "destructive" : "default"} onClick={onConfirm} data-testid={testId}>{confirm}</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/** A details dialog's footer: the actions that remove or reset something on the left, apart from the rest. */
export function DangerZone({ children, aside }: { children: ReactNode; aside?: ReactNode }) {
  return (
    <DialogFooter className="sm:justify-between">
      <div className="flex flex-wrap gap-2">{children}</div>
      {aside}
    </DialogFooter>
  )
}
