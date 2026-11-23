import { Platform } from "react-native"
import Constants from "expo-constants"

import { DEVICE_TOKEN } from "@/store"
import type { DiagnosticsInput, PushKind, ServerFacts } from "~/diagnostics/report"
import { subscriptionKind } from "~/push/channels"
import type { PushManager } from "~/push/provider"
import type { ServerConnection } from "~/servers/connection"
import type { Registry, ServerRecord } from "~/servers/registry"
import { storedPairing } from "~/servers/trust"
import { applePush, push } from "../../modules/push"

/** How long the report waits for a server to say when it last accepted a test push. */
const LAST_ACCEPTED_WAIT_MS = 5000
const ONLINE = "online"

function withinWait<T>(promise: Promise<T>): Promise<T | null> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve(null), LAST_ACCEPTED_WAIT_MS)
    promise.then(resolve, () => resolve(null)).finally(() => clearTimeout(timer))
  })
}

function pushKind(manager: PushManager): PushKind | null {
  if (applePush) return "apns"
  const channel = manager.device.getState().channel
  return channel === null ? null : subscriptionKind(channel)
}

async function serverFacts(server: ServerRecord, connection: ServerConnection | null, manager: PushManager, registry: Registry): Promise<ServerFacts> {
  const storage = registry.storageFor(server.id)
  const pairing = storedPairing(storage)
  const registration = manager.registration(server.id)
  const { enabled, status, failure: pushError } = registration.state.getState()
  const state = connection?.store.getState()
  const online = state?.connection === ONLINE
  return {
    name: server.name,
    id: server.id,
    urls: [...server.addresses.map(({ url }) => url), ...(server.lastWorking ? [server.lastWorking] : [])],
    secrets: [storage.getItem(DEVICE_TOKEN), ...(pairing.kind === "paired" ? [pairing.pairing.server, pairing.pairing.device, pairing.pairing.key] : [])],
    version: state?.info?.version ?? null,
    features: state?.serverFeatures ?? [],
    connection: state?.connection ?? "connecting",
    failure: state?.connectionFailure ?? connection?.probeFailure.getState() ?? null,
    probes: connection?.probes.getState() ?? {},
    pairing: pairing.kind,
    push: { enabled, status, error: pushError, lastAccepted: online && enabled ? await withinWait(registration.lastAccepted()) : null },
    follows: push?.follows(server.id) ?? [],
    pendingUnfollows: push?.pendingUnfollows().filter(({ instance }) => instance === server.id) ?? [],
    outbox: state?.outbox ?? [],
  }
}

/** What the diagnostics report reads, gathered from every paired server at once. */
export async function collectDiagnostics(registry: Registry, connectionFor: (id: string) => ServerConnection | null, manager: PushManager): Promise<DiagnosticsInput> {
  manager.readAgain()
  const device = manager.device.getState()
  const live = manager.liveSettings.getState()
  const extra = Constants.expoConfig?.extra
  const servers = registry.state.getState().servers
  return {
    createdAt: new Date().toISOString(),
    app: {
      version: Constants.expoConfig?.version ?? null,
      build: typeof extra?.build === "string" ? extra.build : null,
      variant: typeof extra?.appVariant === "string" ? extra.appVariant : null,
      os: Platform.OS,
      osVersion: String(Platform.Version),
    },
    device: { notificationsAllowed: device.allowed, distributor: pushKind(manager), promotion: device.promotion, followTurns: live.followTurns, countsOnly: live.countsOnly },
    servers: await Promise.all(servers.map((server) => serverFacts(server, connectionFor(server.id), manager, registry))),
  }
}
