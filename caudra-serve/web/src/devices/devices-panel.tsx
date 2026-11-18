import { useEffect } from "react"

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
import {
  Sheet,
  SheetBody,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "#web/components/ui/sheet"
import { HelpButton } from "#web/docs/help-button"
import { ConnectSection } from "#web/connect/connect-section"
import type { Device, NotSaved } from "@/devices/api"
import { PairDeviceDialog } from "#web/devices/pair-device-dialog"
import { useApp } from "@/store"

/** A sheet the shell opens, and where the keyboard goes when it closes. */
export interface PanelSheet {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCloseAutoFocus: (event: Event) => void
}

export const DEVICES_DETAIL =
  "Each browser stays signed in until it goes unused for 30 days, 90 days pass since it signed in, or it is signed out here. Sign in another with Pair a device, or with a link caudra serve pair prints."
export const NO_DEVICES = "No browser is signed in."
export const UNSAVED_SIGN_OUTS: Record<NotSaved, string> = {
  file_removed:
    "Caudra couldn't save a sign-out below, so it removed its list of signed-in browsers instead: a restart of the server would sign every browser out. Check that the state directory is writable, then retry.",
  file_kept:
    "Caudra couldn't save a sign-out below, so a restart of the server would sign that browser back in. Check that the state directory is writable, then retry.",
}
export const NOT_SAVED = "Signed out, not saved"
export const SIGN_OUT_ALL_DETAIL =
  "Every browser, this one too, signs in again with a fresh link, and their chats and terminals close here. Sessions keep running on the server."
const HOUR_MS = 60 * 60 * 1000
export const RECENT = "in the last hour"
const TIME_FORMAT: Intl.DateTimeFormatOptions = { dateStyle: "medium", timeStyle: "short" }

/** An ISO time, or UTC milliseconds. */
export function formatTime(time: string | number): string {
  return new Date(time).toLocaleString(undefined, TIME_FORMAT)
}

/** The server keeps a device's last use to the hour. */
export function lastUsed(iso: string, now: number): string {
  return now - Date.parse(iso) < HOUR_MS ? RECENT : formatTime(iso)
}

export function pushText(service: string): string {
  return `Notifications through ${service}`
}

function DeviceRow({ device }: { device: Device }) {
  const signOut = useApp((state) => state.signOutDevice)
  return (
    <li className="flex items-start justify-between gap-3 py-3" data-testid="device-row" data-device-id={device.id}>
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="flex items-center gap-2 font-medium">
          {device.label}
          {device.current && (
            <Badge variant="secondary" data-testid="this-device">
              This device
            </Badge>
          )}
        </span>
        <span className="text-xs text-muted-foreground">Signed in {formatTime(device.created_at)}</span>
        {device.unsaved_sign_out ? (
          <span className="text-xs text-amber-600 dark:text-amber-400" data-testid="unsaved-sign-out">
            {NOT_SAVED}
          </span>
        ) : (
          <>
            <span className="text-xs text-muted-foreground">Last used {lastUsed(device.last_seen, Date.now())}</span>
            <span className="text-xs text-muted-foreground" data-testid="device-expires">
              Expires {formatTime(device.expires_at)}
            </span>
            {device.push && (
              <span className="text-xs text-muted-foreground" data-testid="device-push">
                {pushText(device.push)}
              </span>
            )}
          </>
        )}
      </div>
      {device.unsaved_sign_out ? (
        <Button size="sm" variant="outline" onClick={() => void signOut(device.id)} data-testid="retry-sign-out">
          Retry
        </Button>
      ) : (
        <Button size="sm" variant="outline" onClick={() => void signOut(device.id)} data-testid="sign-out-device">
          Sign out
        </Button>
      )}
    </li>
  )
}

function SignOutAll() {
  const signOutAll = useApp((state) => state.signOutEveryDevice)
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button variant="destructive" data-testid="sign-out-all">
          Sign out every device
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Sign out every device?</AlertDialogTitle>
          <AlertDialogDescription>{SIGN_OUT_ALL_DETAIL}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => void signOutAll()} data-testid="confirm-sign-out-all">
            Sign out all
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

export function DeviceList() {
  const devices = useApp((state) => state.devices)
  const error = useApp((state) => state.devicesError)
  const notSaved = devices?.find((device) => device.unsaved_sign_out !== null)?.unsaved_sign_out
  return (
    <SheetBody className="flex flex-col">
      {notSaved && (
        <p role="alert" className="text-xs text-amber-600 dark:text-amber-400" data-testid="devices-warning">
          {UNSAVED_SIGN_OUTS[notSaved]}
        </p>
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive" data-testid="devices-error">
          {error}
        </p>
      )}
      {devices?.length === 0 && <p className="text-muted-foreground">{NO_DEVICES}</p>}
      {devices && devices.length > 0 && (
        <ul className="divide-y">
          {devices.map((device) => (
            <DeviceRow key={device.id} device={device} />
          ))}
        </ul>
      )}
    </SheetBody>
  )
}

/** The list of signed-in browsers, read fresh each time it opens. */
export function DevicesPanel({ open, onOpenChange, onCloseAutoFocus }: PanelSheet) {
  const refresh = useApp((state) => state.refreshDevices)
  useEffect(() => {
    if (open) void refresh()
  }, [open, refresh])
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent onCloseAutoFocus={onCloseAutoFocus}>
        <SheetHeader>
          <div className="flex items-center gap-1">
            <SheetTitle>Devices</SheetTitle>
            <SheetClose asChild>
              <HelpButton topic="devices" label="Devices" />
            </SheetClose>
          </div>
          <SheetDescription>{DEVICES_DETAIL}</SheetDescription>
        </SheetHeader>
        <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          {open && <div className="px-4 pb-3"><ConnectSection /></div>}
          <DeviceList />
        </div>
        <SheetFooter>
          <PairDeviceDialog />
          <SignOutAll />
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}
