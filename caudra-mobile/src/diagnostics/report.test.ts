import { expect, test } from "bun:test"

import { diagnosticsReport, serverLabel, type DiagnosticsInput, type ServerFacts } from "./report"

const MARKERS = {
  name: "Marker Laptop Name",
  id: "marker-server-id-7f3a",
  directHost: "marker-direct.lan",
  tailnetAddress: "100.88.77.66",
  connectHost: "marker-otter.d.caudra.net",
  lastWorking: "http://192.168.77.12:22837",
  token: "markerTokenValue0123456789",
  pairingKey: "markerPairingKey0123456789abcdef",
  pairingDevice: "marker-device-0001",
  session: "0190marker00000000000000session",
  node: "marker-node-name",
  prompt: "Marker prompt text about the secret plan",
  title: "Marker session title",
  path: "/home/marker-user/projects/secret",
  account: "marker.person@example.org",
}

const SERVER: ServerFacts = {
  name: MARKERS.name,
  id: MARKERS.id,
  urls: [`http://${MARKERS.directHost}:22837`, `http://${MARKERS.tailnetAddress}:22837`, `https://${MARKERS.connectHost}`, MARKERS.lastWorking],
  secrets: [MARKERS.token, MARKERS.pairingKey, MARKERS.pairingDevice, null],
  version: "0.3.0-preview.1",
  features: ["session-rename", "queue-lanes"],
  connection: "unreachable",
  failure: "timeout",
  probes: { direct: "timeout", tailscale: "unreachable", connect: "answered" },
  pairing: "paired",
  push: {
    enabled: true,
    status: "error",
    error: `Could not reach ${MARKERS.directHost} (${MARKERS.tailnetAddress}) at ${MARKERS.lastWorking}/api/devices for ${MARKERS.account} in ${MARKERS.path}, session ${MARKERS.session} on ${MARKERS.name} with ${MARKERS.token} and https://${MARKERS.connectHost}/x`,
    lastAccepted: "2026-11-19T10:00:00.000Z",
  },
  follows: [{ node: MARKERS.node, session: MARKERS.session, gen: 1 }, { node: MARKERS.node, session: "other", gen: 2 }],
  pendingUnfollows: [{ instance: MARKERS.id, node: MARKERS.node, session: MARKERS.session, gen: 1 }],
  outbox: [{ sessionId: MARKERS.session, title: MARKERS.title, text: MARKERS.prompt }],
}

const INPUT: DiagnosticsInput = {
  createdAt: "2026-11-19T12:00:00.000Z",
  app: { version: "0.1.0", build: "50bf1870e", variant: "dev", os: "android", osVersion: "36" },
  device: { notificationsAllowed: true, distributor: "unifiedpush", promotion: "allowed", followTurns: true, countsOnly: false },
  servers: [SERVER, { ...SERVER, name: "Second Marker Box", id: "marker-second-id", push: { ...SERVER.push, error: null } }],
}

test("no sensitive field reaches the report", () => {
  const report = diagnosticsReport(INPUT)
  for (const marker of [...Object.values(MARKERS), "Second Marker Box", "marker-second-id"]) {
    expect(report).not.toContain(marker)
  }
  expect(report.toLowerCase()).not.toContain("marker")
})

test("a secret that long text would cut short is still redacted whole", () => {
  const error = `${"a ".repeat(146)}${MARKERS.token}`
  const report = diagnosticsReport({ ...INPUT, servers: [{ ...SERVER, push: { ...SERVER.push, error } }] })
  expect(report.toLowerCase()).not.toContain("marker")
})

test("the report keeps what diagnoses a connection, under stable server labels", () => {
  const report = JSON.parse(diagnosticsReport(INPUT))
  expect(report.app).toEqual(INPUT.app)
  expect(report.device).toEqual(INPUT.device)
  expect(report.servers.map((server: { server: string }) => server.server)).toEqual([serverLabel(0), serverLabel(1)])
  expect(report.servers[0]).toMatchObject({
    version: SERVER.version,
    features: SERVER.features,
    connection: "unreachable",
    failure: "timeout",
    probes: SERVER.probes,
    pairing: "paired",
    push: { enabled: true, status: "error", lastAccepted: SERVER.push.lastAccepted },
    liveCards: { following: 2, unfollowsQueued: 1 },
    outbox: 1,
  })
  expect(report.servers[0].push.error).toContain(serverLabel(0))
  expect(report.servers[1].push.error).toBeNull()
})
