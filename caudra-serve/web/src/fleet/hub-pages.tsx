import { lazy, Suspense, useEffect } from "react"

import { ConnectSection } from "#web/connect/connect-section"
import { DEVICES_DETAIL, DeviceList, ManageDevices } from "#web/devices/devices-panel"
import { PairDeviceDialog } from "#web/devices/pair-device-dialog"
import { NOTIFICATIONS } from "#web/components/settings-menu"
import { PageHeader } from "#web/fleet/layout"
import { BrowserNotifications } from "#web/push/browser-notifications"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

export const INTEGRATIONS_DETAIL = "Services this server connects to. Credentials stay on its machine."
export const PUSH_DETAIL =
  "With notifications on, this browser shows an alert when a session needs you, finishes, or fails, or when the inbox holds something to review. It shows none while a Caudra tab on this address has focus."
const IntegrationsSettings = lazy(() => import("#web/integrations/settings-dialog"))

/** The browsers signed in to the server, read fresh each time the page opens. */
export function DevicesPage() {
  const refresh = useApp((state) => state.refreshDevices)
  useEffect(() => {
    void refresh()
  }, [refresh])
  return (
    <>
      <PageHeader title="Devices" topic="devices" description={DEVICES_DETAIL} actions={<><PairDeviceDialog /><ManageDevices /></>} />
      <DeviceList />
    </>
  )
}

export function IntegrationsPage() {
  return (
    <>
      <PageHeader title="Integrations" topic="integrations" description={INTEGRATIONS_DETAIL} />
      <Suspense fallback={null}>
        <IntegrationsSettings />
      </Suspense>
    </>
  )
}

/** Whether this browser shows the server's alerts. */
export function PushPage() {
  return (
    <>
      <PageHeader title={NOTIFICATIONS} topic="notifications" description={PUSH_DETAIL} />
      <BrowserNotifications />
    </>
  )
}

export function ConnectPage() {
  return (
    <>
      <PageHeader title={CONNECT_INTERFACE} topic="connect" />
      <ConnectSection />
    </>
  )
}
