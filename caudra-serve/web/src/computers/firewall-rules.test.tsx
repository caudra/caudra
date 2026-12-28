import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { deniedText, keepDenied, OFFLINE_POLICY, policyOf, type FirewallPolicy, type FirewallPreset } from "@/computers/firewall"
import { SELF_NODE } from "@/lib/node"
import { seated } from "#web/test/seat"
import { PolicyEditor, type EditPolicy } from "./firewall-rules"

const BLOCKED = ["ads.example.com", "tracker.test"]
const BLOCKING: FirewallPolicy = { ...policyOf("internet", []), denied_hosts: BLOCKED }
const PACKAGES: FirewallPreset = {
  id: "packages", version: 1, name: "Packages",
  policy: { version: 1, mode: "restricted", rules: [{ destination: "pypi.org", protocol: "tcp", port: 443, subdomains: false }] },
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)

async function mount(policy: FirewallPolicy, edit?: EditPolicy) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(seated(<PolicyEditor node={SELF_NODE} policy={policy} edit={edit} disabled={false} offered={[PACKAGES]} />)))
}

test.each([
  ["another mode", "firewall-mode-offline", OFFLINE_POLICY],
  ["a preset", "firewall-preset-packages", PACKAGES.policy],
])("choosing %s keeps the blocked websites", async (_case, control, chosen) => {
  const edit = mock<EditPolicy>(() => undefined)
  await mount(BLOCKING, edit)
  await act(async () => testId(control)!.click())
  expect(edit.mock.calls.map(([policy]) => policy)).toEqual([keepDenied(BLOCKING, chosen)])
  expect(edit.mock.calls[0]![0].denied_hosts).toEqual(BLOCKED)
})

test("an editor lists the blocked websites and offers no way to change them, also in Offline", async () => {
  await mount(keepDenied(BLOCKING, OFFLINE_POLICY), () => undefined)
  const websites = testId("firewall-blocked-websites")!
  expect([...websites.querySelectorAll("li")].map(({ textContent }) => textContent)).toEqual(BLOCKED.map(deniedText))
  expect(websites.querySelectorAll("button, input").length).toBe(0)
})

test("an editor of a firewall that blocks no website says nothing of them", async () => {
  await mount(PACKAGES.policy)
  expect(testId("firewall-blocked-websites") === null).toBe(true)
})
