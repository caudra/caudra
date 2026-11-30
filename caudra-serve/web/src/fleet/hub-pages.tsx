import { lazy, Suspense, useEffect } from "react"

import { ConnectSection } from "#web/connect/connect-section"
import { DEVICES_DETAIL, DeviceList, ManageDevices } from "#web/devices/devices-panel"
import { PairDeviceDialog } from "#web/devices/pair-device-dialog"
import { PageHeader } from "#web/fleet/layout"
import { CONNECT_INTERFACE } from "@/lib/pair-interface"
import { useApp } from "@/store"

export const INTEGRATIONS_DETAIL = "Services this server connects to. Credentials stay on its machine."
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
      <PageHeader title="Integrations" description={INTEGRATIONS_DETAIL} />
      <Suspense fallback={null}>
        <IntegrationsSettings />
      </Suspense>
    </>
  )
}

export function ConnectPage() {
  return (
    <>
      <PageHeader title={CONNECT_INTERFACE} />
      <ConnectSection />
    </>
  )
}
