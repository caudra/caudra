import { afterEach, expect, mock, test } from "bun:test"
import { act, type ReactNode } from "react"
import IntegrationsSettings, { ADD_CONNECTION, CHECKING, CONNECTION_PILLS, ConnectForm, DISCONNECT_WARNING, NOT_CONNECTED, SECURE_CONTEXT_REQUIRED, SERVICE_HELP, tokenHelpUrl } from "./settings-dialog"
import { integrationLogos } from "./registry"
import { cleanup, click, CONNECTION, DESCRIPTOR, HOST, mount } from "./testing"
import type { Connection } from "@/integrations/schema"
import { SPACE_ACCESS_PATH } from "@/spaces/api"
import { TEST_SPACES } from "@/test/spaces"

const SECRET = "one-use-token"
const secure = Object.getOwnPropertyDescriptor(window, "isSecureContext")
afterEach(() => {
  cleanup()
  if (secure) Object.defineProperty(window, "isSecureContext", secure)
  else Reflect.deleteProperty(window, "isSecureContext")
})
const setSecure = (value: boolean) => Object.defineProperty(window, "isSecureContext", { configurable: true, value })
const input = (name: string) => document.querySelector<HTMLInputElement>(`input[name="${name}"]`)!
const submit = () => act(async () => { document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })) })

/** Opens the connection's menu and picks `item`. */
async function choose(item: string) {
  const trigger = document.querySelector<HTMLElement>(`[aria-label="Actions for ${HOST}"]`)!
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  await click([...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(menuItem => menuItem.textContent === item)!)
}

test("secret fields are passwords and insecure pages refuse to send them", async () => {
  setSecure(false)
  const fetch = mock(async () => Response.json(CONNECTION))
  await mount(<ConnectForm descriptor={DESCRIPTOR} />, fetch)
  expect(input("field:token").type).toBe("password")
  expect(input("field:login").type).toBe("text")
  expect(input("host").value).toBe(HOST)
  input("field:token").value = SECRET
  await submit()
  expect(fetch).not.toHaveBeenCalled()
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(SECURE_CONTEXT_REQUIRED)
  const help = document.querySelector("a")!
  expect(help.target).toBe("_blank")
  expect(help.rel).toBe("noreferrer")
})

test("an insecure page the server reached over Tailscale sends the token", async () => {
  setSecure(false)
  const requests: unknown[] = []
  const { store } = await mount(<ConnectForm descriptor={DESCRIPTOR} />, async (_path, init) => {
    if (!init?.body) return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION], tailnet: true })
    requests.push(JSON.parse(String(init.body)))
    return Response.json(CONNECTION)
  })
  expect(document.body.textContent).toContain(SECURE_CONTEXT_REQUIRED)
  await act(() => store.getState().refreshIntegrations())
  expect(document.body.textContent).not.toContain(SECURE_CONTEXT_REQUIRED)
  input("field:token").value = SECRET
  input("field:login").value = "alex"
  await submit()
  expect(requests).toEqual([{ integration: DESCRIPTOR.id, host: HOST, source: "token", fields: { token: SECRET, login: "alex" } }])
  expect(document.querySelector('[role="alert"]')).toBeNull()
})

test.each([true, false])("submitted tokens never enter the store and clear even on failure: %p", async success => {
  setSecure(true)
  const requests: unknown[] = []
  const { store } = await mount(<ConnectForm descriptor={DESCRIPTOR} />, async (_path, init) => {
    if (!init?.body) return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION] })
    requests.push(JSON.parse(String(init.body)))
    return success ? Response.json(CONNECTION) : Response.json({ error: "Credential refused.", reason: "forbidden", retry_at: null }, { status: 403 })
  })
  input("field:token").value = SECRET
  input("field:login").value = "alex"
  await submit()
  expect(requests).toEqual([{ integration: DESCRIPTOR.id, host: HOST, source: "token", fields: { token: SECRET, login: "alex" } }])
  expect(input("field:token").value).toBe("")
  expect(JSON.stringify(store.getState())).not.toContain(SECRET)
  if (!success) expect(document.querySelector('[role="alert"]')?.textContent).toBe("Credential refused.")
})

test("CLI selection sends no token fields even from an insecure page", async () => {
  setSecure(false)
  const requests: unknown[] = []
  await mount(<ConnectForm descriptor={{ ...DESCRIPTOR, default_host: null }} />, async (_path, init) => {
    if (!init?.body) return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION] })
    requests.push(JSON.parse(String(init.body)))
    return Response.json(CONNECTION)
  })
  expect(input("host").required).toBe(true)
  expect(input("host").value).toBe("")
  input("host").value = HOST
  input("field:token").value = SECRET
  await click(document.querySelector<HTMLInputElement>('input[value="cli"]')!)
  expect(document.querySelector('input[type="password"]')).toBeNull()
  await submit()
  expect(requests).toEqual([{ integration: DESCRIPTOR.id, host: HOST, source: "cli", fields: {} }])
})

test.each([null, "other.example.test"])("a fixed host replaces the host field, help link and submitted host with default %p", async default_host => {
  setSecure(true)
  const descriptor = { ...DESCRIPTOR, default_host, fixed_host: HOST, sources: ["token" as const], token_url: "https://{host}/user/settings/applications" }
  const requests: unknown[] = []
  await mount(<ConnectForm descriptor={descriptor} />, async (_path, init) => {
    if (!init?.body) return Response.json({ integrations: [descriptor], connections: [CONNECTION] })
    requests.push(JSON.parse(String(init.body)))
    return Response.json(CONNECTION)
  })
  expect(input("host") === null).toBe(true)
  expect(document.body.textContent).toContain(`Connects to ${HOST}`)
  expect(document.querySelector<HTMLAnchorElement>("a")!.href).toBe(`https://${HOST}/user/settings/applications`)
  for (const _ of [0, 1]) {
    input("field:token").value = SECRET
    input("field:login").value = "alex"
    await submit()
    expect(input("host") === null).toBe(true)
    expect(input("field:token").value).toBe("")
    expect(document.querySelector<HTMLAnchorElement>("a")!.href).toBe(`https://${HOST}/user/settings/applications`)
  }
  expect(requests).toEqual(Array(2).fill({ integration: descriptor.id, host: HOST, source: "token", fields: { token: SECRET, login: "alex" } }))
})

test("access uses the service, login when known, and host of each connection", async () => {
  const requests: unknown[] = []
  const { store } = await mount(<IntegrationsSettings />, async (path, init) => {
    if (path !== SPACE_ACCESS_PATH) return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION, { ...SECOND, account: null }] })
    requests.push(JSON.parse(String(init?.body)))
    return Response.json({ blocked: {} })
  })
  await act(async () => store.setState({ spaces: TEST_SPACES }))
  expect(requests).toEqual([{ part: "connection", items: [`forge:alex on ${HOST}`, `forge:${SECOND.host}`] }])
})

test.each([null, HOST])("disconnect needs confirmation and recheck uses the saved connection with fixed host %p", async fixed_host => {
  const descriptor = { ...DESCRIPTOR, fixed_host }
  const paths: string[] = []
  await mount(<IntegrationsSettings />, async (path, init) => {
    paths.push(`${init?.method ?? "GET"} ${path}`)
    if (init?.method === "DELETE") return new Response(null, { status: 204 })
    return Response.json(path.endsWith("/probe") ? CONNECTION : { integrations: [descriptor], connections: [CONNECTION] })
  })
  await choose("Recheck")
  expect(paths).toContain(`POST /api/integrations/connections/${CONNECTION.id}/probe`)
  await choose("Disconnect…")
  expect(paths.some(path => path.startsWith("DELETE"))).toBe(false)
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(DISCONNECT_WARNING)
  const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')].find(button => button.textContent === "Disconnect")!
  await click(confirm)
  expect(paths).toContain(`DELETE /api/integrations/connections/${CONNECTION.id}`)
})

test("each service shows its connections with their state, and its form only once asked, until it connects", async () => {
  setSecure(true)
  const other = { ...DESCRIPTOR, id: "other", name: "Other" }
  let connections: Connection[] = [{ ...CONNECTION, status: "unreachable", detail: "No answer." }]
  await mount(<IntegrationsSettings />, async (path, init) => {
    if (path.endsWith("/probe")) return Response.json(connections[0])
    if (init?.method === "POST") {
      connections = [...connections, { ...CONNECTION, id: "other-connection", integration: other.id }]
      return Response.json(connections[1])
    }
    return Response.json({ integrations: [DESCRIPTOR, other], connections })
  })
  const [forge, rest] = [...document.querySelectorAll("section")]
  expect(forge.textContent).toContain(CONNECTION_PILLS.unreachable.label)
  expect(forge.textContent).toContain("No answer.")
  expect(rest.textContent).toContain(NOT_CONNECTED)
  expect(document.querySelector("form")).toBeNull()

  await click([...rest.querySelectorAll("button")].find(button => button.textContent === ADD_CONNECTION)!)
  expect(rest.querySelector("form")).not.toBeNull()
  expect(forge.querySelector("form")).toBeNull()
  input("field:token").value = SECRET
  await submit()

  expect(rest.querySelector("form")).toBeNull()
  expect(rest.textContent).toContain(CONNECTION_PILLS.connected.label)
  expect(rest.textContent).not.toContain(NOT_CONNECTED)
})

test("site descriptors ask for a site, email and secret token without a default host", async () => {
  setSecure(true)
  const descriptor = { ...DESCRIPTOR, default_host: null, host_label: "Site", sources: ["token" as const], fields: [
    { id: "email", label: "Email", secret: false, placeholder: "Account email" },
    { id: "token", label: "API token", secret: true, placeholder: "Token" },
  ] }
  const requests: unknown[] = []
  await mount(<ConnectForm descriptor={descriptor} />, async (_path, init) => {
    if (!init?.body) return Response.json({ integrations: [descriptor], connections: [CONNECTION] })
    requests.push(JSON.parse(String(init.body)))
    return Response.json(CONNECTION)
  })
  expect(input("host").value).toBe("")
  expect(input("host").required).toBe(true)
  expect(input("field:email").type).toBe("text")
  expect(input("field:token").type).toBe("password")
  expect(document.body.textContent).toContain("Site")
  input("host").value = HOST
  input("field:email").value = "alex@example.test"
  input("field:token").value = SECRET
  await submit()
  expect(requests).toEqual([{ integration: descriptor.id, host: HOST, source: "token", fields: { email: "alex@example.test", token: SECRET } }])
})

test("CLI names and token links come from the descriptor and selected host", async () => {
  setSecure(true)
  const descriptor = { ...DESCRIPTOR, cli_name: "glab", token_url: "https://{host}/-/user_settings/personal_access_tokens?name=Caudra&scopes=api" }
  await mount(<ConnectForm descriptor={descriptor} />, async () => Response.json(CONNECTION))
  expect(document.body.textContent).toContain("Use this machine's glab login")
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input("host"), `${HOST.toUpperCase()}:8443`)
    input("host").dispatchEvent(new Event("input", { bubbles: true }))
  })
  expect(document.querySelector<HTMLAnchorElement>("a")!.href).toBe(`https://${HOST}:8443/-/user_settings/personal_access_tokens?name=Caudra&scopes=api`)
  expect(tokenHelpUrl(descriptor.token_url, "")).toBeNull()
  expect(tokenHelpUrl(descriptor.token_url, `user@${HOST}`)).toBeNull()
  expect(tokenHelpUrl(descriptor.token_url, `${HOST}/wrong`)).toBeNull()
})

const PROBE_REFUSED = "The probe could not start."
const SERVER_ERROR = 500
const SECOND: Connection = { ...CONNECTION, id: "second", host: "second.example.test" }
const probePath = (connection: Connection) => `POST /api/integrations/connections/${connection.id}/probe`

/** Answers the list with both connections, holds each probe until the test lets it answer, and notes every request. */
async function mountHeld(page: ReactNode) {
  const answers: ((answer: Response) => void)[] = []
  const paths: string[] = []
  await mount(page, async (path, init) => {
    paths.push(`${init?.method ?? "GET"} ${path}`)
    if (path.endsWith("/probe")) return new Promise<Response>(resolve => answers.push(resolve))
    return Response.json({ integrations: [DESCRIPTOR], connections: [CONNECTION, SECOND] })
  })
  const rows = () => [...document.querySelectorAll('[data-testid="integration-connection"]')].map(row => row.textContent ?? "")
  const lists = () => paths.filter(path => path === "GET /api/integrations").length
  return { answers, paths, rows, lists }
}

test("opening the page reads the list, rechecks every connection at once, and each row ends with its own answer", async () => {
  const { answers, paths, rows, lists } = await mountHeld(<IntegrationsSettings />)
  expect(paths.indexOf("GET /api/integrations")).toBeLessThan(paths.indexOf(probePath(CONNECTION)))
  expect(paths.filter(path => path.endsWith("/probe"))).toEqual([probePath(CONNECTION), probePath(SECOND)])
  expect(rows().every(row => row.includes(CHECKING))).toBe(true)
  const listed = lists()

  await act(async () => { answers[0]!(Response.json({ ...CONNECTION, status: "unreachable" })) })
  expect(rows().map(row => row.includes(CHECKING))).toEqual([false, true])
  expect(rows()[0]).toContain(CONNECTION_PILLS.unreachable.label)
  expect(lists()).toBe(listed)

  await act(async () => { answers[1]!(Response.json(SECOND)) })
  expect(rows().some(row => row.includes(CHECKING))).toBe(false)
  expect(lists()).toBe(listed + 1)
})

test("a second page open while the rechecks run starts none again", async () => {
  const { paths } = await mountHeld(<><IntegrationsSettings /><IntegrationsSettings /></>)

  expect(paths.filter(path => path.endsWith("/probe"))).toEqual([probePath(CONNECTION), probePath(SECOND)])
})

test("a recheck that fails shows why on its own row", async () => {
  const { answers, rows } = await mountHeld(<IntegrationsSettings />)

  await act(async () => { answers[0]!(Response.json({ error: PROBE_REFUSED }, { status: SERVER_ERROR })) })

  expect(rows()[0]).toContain(PROBE_REFUSED)
  expect(rows()[1]).toContain(CHECKING)
})

test("every service the server knows has its own help", () => {
  expect(Object.keys(integrationLogos).filter(id => !SERVICE_HELP[id])).toEqual([])
})
