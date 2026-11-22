import { useEffect, useState } from "react"
import { BellIcon, CircleAlertIcon, InfoIcon, LogOutIcon, MonitorSmartphoneIcon, RotateCwIcon } from "lucide-react"

import { ConfirmAction, DangerZone } from "#web/components/surfaces/confirm-action"
import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { PanelHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Sheet, SheetBody, SheetContent, SheetFooter } from "#web/components/ui/sheet"
import { ConnectSection } from "#web/connect/connect-section"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import type { Device } from "@/devices/api"
import { formatTime, lastUsed, NOT_SAVED, pushText, UNSAVED_SIGN_OUTS } from "@/devices/text"
import { lastRouteLabel, routeDetail, routesLabel } from "@/lib/route"
import { PairDeviceDialog } from "#web/devices/pair-device-dialog"
import { useApp } from "@/store"

/** A sheet the shell opens, and where the keyboard goes when it closes. */
export interface PanelSheet {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCloseAutoFocus: (event: Event) => void
}

export const DEVICES_DETAIL = "Browsers signed in to this server."
export const NO_DEVICES = "No browser is signed in."
export const SIGN_OUT_ALL_DETAIL =
  "Every browser, this one too, signs in again with a fresh link, and their chats and terminals close here. Sessions keep running on the server."
export const DEVICE_LIFETIME = "A browser stays signed in until it goes unused for 30 days, or 90 days after it signed in."
export const THIS_DEVICE = "This device"
export const MANAGE_DEVICES = "Manage devices"
export const SIGNED_IN = "Signed in"

function deviceActions(label: string): string {
  return `Actions for ${label}`
}

function DeviceRow({ device, onDetails }: { device: Device; onDetails: () => void }) {
  const signOut = useApp((state) => state.signOutDevice)
  const unsaved = device.unsaved_sign_out !== null
  const routes = device.routes ?? []
  const online = !unsaved && routes.length > 0
  return (
    <ListCard
      icon={MonitorSmartphoneIcon}
      title={device.label}
      onOpen={onDetails}
      data-testid="device-row"
      data-device-id={device.id}
      pills={
        <>
          {device.current && <StatusPill size="sm" label={THIS_DEVICE} data-testid="this-device" />}
          {online && <StatusPill size="sm" tone="ok" live label={routesLabel(routes)} data-testid="device-routes" />}
          {unsaved && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={NOT_SAVED} data-testid="unsaved-sign-out" />}
        </>
      }
      meta={
        !unsaved && (
          <>
            <span>Last used {lastUsed(device.last_seen, Date.now())}</span>
            {!online && device.last_route && (
              <>
                <span aria-hidden>·</span>
                <span data-testid="device-last-route">{lastRouteLabel(device.last_route)}</span>
              </>
            )}
            {device.push && (
              <span role="img" className="inline-flex" aria-label={pushText(device.push)} title={pushText(device.push)} data-testid="device-push">
                <BellIcon aria-hidden className="size-3" />
              </span>
            )}
          </>
        )
      }
      aside={
        unsaved && (
          <Button size="icon-sm" variant="outline" className="pointer-coarse:size-11" aria-label="Retry the sign-out" title="Retry the sign-out" onClick={() => void signOut(device.id)} data-testid="retry-sign-out">
            <RotateCwIcon />
          </Button>
        )
      }
      menu={
        <RowMenu
          label={deviceActions(device.label)}
          actions={[
            { label: "Details…", icon: InfoIcon, onSelect: onDetails, movesFocus: true },
            ...(unsaved ? [] : [{ label: "Sign out", icon: LogOutIcon, destructive: true, onSelect: () => void signOut(device.id), testId: "sign-out-device" }]),
          ]}
        />
      }
    />
  )
}

/** When a browser signed in and was last used, when it expires, and how it gets notifications, with its sign-out. */
function DeviceDetails({ device, onOpenChange }: { device: Device | undefined; onOpenChange: (open: boolean) => void }) {
  const signOut = useApp((state) => state.signOutDevice)
  const returnFocus = useFocusReturn(device !== undefined)
  const connections = device?.routes?.length ? device.routes : device?.last_route ? [device.last_route] : []
  return (
    <Dialog open={device !== undefined} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus} data-testid="device-details">
        {device && (
          <>
            <DialogHeader>
              <div className="flex flex-wrap items-center gap-2">
                <DialogTitle>{device.label}</DialogTitle>
                {device.current && <StatusPill size="sm" label={THIS_DEVICE} />}
              </div>
              <DialogDescription>{DEVICE_LIFETIME}</DialogDescription>
            </DialogHeader>
            <DialogBody>
              <DetailList>
                <DetailRow name={SIGNED_IN}>{formatTime(device.created_at)}</DetailRow>
                <DetailRow name="Last used">{lastUsed(device.last_seen, Date.now())}</DetailRow>
                <DetailRow name="Expires" testId="device-expires">{formatTime(device.expires_at)}</DetailRow>
                <DetailRow name="Notifications" testId="device-notifications">{device.push ? pushText(device.push) : "Off"}</DetailRow>
                {connections.length > 0 && (
                  <DetailRow name={device.routes?.length ? "Connected via" : "Last connected via"} testId="device-connections">
                    <ul>
                      {connections.map((route) => (
                        <li key={routeDetail(route)}>{routeDetail(route)}</li>
                      ))}
                    </ul>
                  </DetailRow>
                )}
              </DetailList>
            </DialogBody>
            <DangerZone>
              {device.unsaved_sign_out === null && (
                <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" onClick={() => void signOut(device.id)} data-testid="device-details-sign-out">
                  <LogOutIcon />
                  Sign out
                </Button>
              )}
            </DangerZone>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}

/** The menu of what changes every browser at once. */
function ManageDevices() {
  const signOutAll = useApp((state) => state.signOutEveryDevice)
  const [confirming, setConfirming] = useState(false)
  return (
    <>
      <RowMenu
        label={MANAGE_DEVICES}
        testId="manage-devices"
        actions={[{ label: "Sign out every device…", icon: LogOutIcon, destructive: true, movesFocus: true, onSelect: () => setConfirming(true), testId: "sign-out-all" }]}
      />
      <ConfirmAction
        open={confirming}
        onOpenChange={setConfirming}
        title="Sign out every device?"
        detail={SIGN_OUT_ALL_DETAIL}
        confirm="Sign out all"
        onConfirm={() => void signOutAll()}
        testId="confirm-sign-out-all"
      />
    </>
  )
}

export function DeviceList() {
  const devices = useApp((state) => state.devices)
  const error = useApp((state) => state.devicesError)
  const [shown, setShown] = useState<string | null>(null)
  const notSaved = devices?.find((device) => device.unsaved_sign_out !== null)?.unsaved_sign_out
  return (
    <SheetBody className="flex flex-col gap-2 pb-3">
      <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{SIGNED_IN}</h3>
      {notSaved && <Notice tone="warning" role="alert" data-testid="devices-warning">{UNSAVED_SIGN_OUTS[notSaved]}</Notice>}
      {error && <Notice tone="danger" role="alert" data-testid="devices-error">{error}</Notice>}
      {devices?.length === 0 && <EmptyState icon={MonitorSmartphoneIcon}>{NO_DEVICES}</EmptyState>}
      {devices && devices.length > 0 && (
        <ul className="flex flex-col gap-2">
          {devices.map((device) => (
            <DeviceRow key={device.id} device={device} onDetails={() => setShown(device.id)} />
          ))}
        </ul>
      )}
      <DeviceDetails device={devices?.find((device) => device.id === shown)} onOpenChange={(open) => { if (!open) setShown(null) }} />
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
        <PanelHeader title="Devices" topic="devices" description={DEVICES_DETAIL} actions={<ManageDevices />} />
        <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          {open && <div className="px-4 pb-3"><ConnectSection /></div>}
          <DeviceList />
        </div>
        <SheetFooter>
          <PairDeviceDialog />
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}
