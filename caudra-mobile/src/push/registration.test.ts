import { afterEach, describe, expect, jest, test } from "bun:test"

import { Refused } from "@/lib/api"

import {
  ANSWER_WAIT_MS, createRegistration, DELETE_KEY, DISTRIBUTOR_REQUIRED, GOOGLE_NO_ANSWER, GOOGLE_UNAVAILABLE, googleRefused, MISSED_PATH, NO_ANSWER,
  PREFERENCE_KEY, PUSH_PATH, REGISTRATION_FAILED, REGISTRATION_RETRIES, STATUS_KEY, VAPID_PATH, pushFailure, type RegistrationDeps,
} from "./registration"

const KEY = "server-vapid-key"
const SUBSCRIPTION = { endpoint: "https://push.example/subscription", p256dh: "public-key", auth: "auth-secret" }
const UNAVAILABLE = JSON.stringify({ reason: "unavailable", message: "Push notifications could not start on the running server." })
const UNEXPLAINED = "Conflict"
const OFFLINE = "Network request failed"
const CURSOR = 1_764_000_000_000_000
const GENERATION = 3

function setup(preference: boolean | null = true) {
  const storage = new Map<string, string>()
  if (preference !== null) storage.set(PREFERENCE_KEY, String(preference))
  const requests: { path: string; init?: RequestInit }[] = []
  const keys: string[] = []
  let unregistered = 0
  const deps: RegistrationDeps = {
    storage: { getItem: (key) => storage.get(key) ?? null, setItem: (key, value) => { storage.set(key, value) }, removeItem: (key) => { storage.delete(key) } },
    request: async (path, init) => {
      requests.push({ path, init })
      return path === VAPID_PATH ? Response.json({ public_key: KEY }) : new Response(null, { status: 204 })
    },
    register: (key) => { keys.push(key) },
    unregister: () => { unregistered++ },
    subscription: () => null,
    kind: () => "unifiedpush",
  }
  const registration = createRegistration(deps)
  return { registration, deps, storage, requests, keys, unregistered: () => unregistered }
}

/** Counts registrations that found no endpoint yet, resolving `next` at each one, since a retry runs from a timer. */
function countRegistrations(deps: RegistrationDeps) {
  let next = Promise.withResolvers<void>()
  let count = 0
  deps.subscription = () => { count++; next.resolve(); return null }
  return {
    count: () => count,
    async after(ms: number) {
      next = Promise.withResolvers<void>()
      jest.advanceTimersByTime(ms)
      await next.promise
    },
  }
}

afterEach(() => { jest.useRealTimers() })

describe("push registration", () => {
  test("asks a push service that never answers again, then says it did not answer", async () => {
    jest.useFakeTimers()
    const { registration, deps, requests } = setup()
    const registrations = countRegistrations(deps)
    await registration.start()
    for (let attempt = 0; attempt < REGISTRATION_RETRIES; attempt++) {
      expect(registration.state.getState().status).toBe("starting")
      await registrations.after(ANSWER_WAIT_MS * 2 ** attempt)
    }
    expect(registrations.count()).toBe(REGISTRATION_RETRIES + 1)
    jest.advanceTimersByTime(ANSWER_WAIT_MS * 2 ** REGISTRATION_RETRIES)
    expect(registration.state.getState()).toMatchObject({ status: "error", detail: NO_ANSWER, failure: { kind: "push-service-silent", httpStatus: null } })
    expect(requests.every(({ init }) => init?.method !== "PUT")).toBe(true)
  })

  test("an endpoint that arrives stops asking the push service again", async () => {
    jest.useFakeTimers()
    const { registration, deps } = setup()
    const registrations = countRegistrations(deps)
    await registration.start()
    await registrations.after(ANSWER_WAIT_MS)
    await registration.registered(SUBSCRIPTION)
    jest.advanceTimersByTime(ANSWER_WAIT_MS * 2 ** REGISTRATION_RETRIES * 2)
    expect(registrations.count()).toBe(2)
    expect(registration.state.getState().status).toBe("on")
  })

  test("waits for the explainer, and remembers declining it", async () => {
    const { registration, storage, keys } = setup(null)
    expect(registration.state.getState().enabled).toBeNull()
    await registration.start()
    expect(keys).toEqual([])
    await registration.setEnabled(false)
    expect(storage.get(PREFERENCE_KEY)).toBe("false")
  })

  test("denied permission remembers intent without registering", async () => {
    const { registration, requests, storage } = setup(null)
    await registration.setEnabled(true, false)
    expect(registration.state.getState().status).toBe("permission")
    expect(storage.get(PREFERENCE_KEY)).toBe("true")
    expect(requests).toEqual([])
  })

  test("registers with this server's key at every start and uploads only subscription fields", async () => {
    const { registration, requests, keys } = setup()
    await registration.start()
    await registration.registered(SUBSCRIPTION)
    await registration.start()
    expect(keys).toEqual([KEY, KEY])
    const put = requests.find(({ init }) => init?.method === "PUT")!
    expect(put.path).toBe(PUSH_PATH)
    expect(JSON.parse(String(put.init?.body))).toEqual({ ...SUBSCRIPTION, kind: "unifiedpush" })
  })

  test("names the live card schema only when the phone renders the card", async () => {
    const { registration, deps, requests } = setup()
    deps.subscription = () => SUBSCRIPTION
    deps.live = 1
    await registration.start()
    expect(JSON.parse(String(requests[1]?.init?.body))).toEqual({ ...SUBSCRIPTION, kind: "unifiedpush", live: 1 })
  })

  test("restores a native endpoint delivered while JavaScript was stopped", async () => {
    const { registration, deps, requests } = setup()
    deps.subscription = () => SUBSCRIPTION
    deps.kind = () => "fcm"
    await registration.start()
    expect(JSON.parse(String(requests[1]?.init?.body))).toEqual({ ...SUBSCRIPTION, kind: "fcm" })
    expect(registration.state.getState().status).toBe("on")
  })

  test("uploads the subscription an asynchronous register makes, as on iOS", async () => {
    const { registration, deps, requests } = setup()
    let subscription: typeof SUBSCRIPTION | null = null
    deps.register = async () => { subscription = SUBSCRIPTION }
    deps.subscription = () => subscription
    deps.kind = () => "apns"
    await registration.start()
    expect(JSON.parse(String(requests[1]?.init?.body))).toEqual({ ...SUBSCRIPTION, kind: "apns" })
    expect(registration.state.getState().status).toBe("on")
  })

  test("a register that fails shows its reason and uploads nothing", async () => {
    const { registration, deps, requests } = setup()
    deps.register = async () => { throw new Error(OFFLINE) }
    deps.subscription = () => SUBSCRIPTION
    await registration.start()
    expect(requests.map(({ path }) => path)).toEqual([VAPID_PATH])
    expect(registration.state.getState()).toMatchObject({ status: "error", detail: OFFLINE, failure: { kind: "push-service", httpStatus: null } })
  })

  test("remembers unavailable push without retrying or registering", async () => {
    const { registration, deps, storage, keys } = setup()
    let requests = 0
    deps.request = async () => { requests++; throw Object.assign(new Error(UNAVAILABLE), { status: 409 }) }
    await registration.start()
    expect(requests).toBe(1)
    expect(keys).toEqual([])
    expect(storage.get(STATUS_KEY)).toBe("unavailable")
    expect(createRegistration(deps).state.getState().status).toBe("unavailable")
  })

  test("unknown stored statuses mean unavailable, but a previous registration must start again", () => {
    const { deps, storage } = setup()
    storage.set(STATUS_KEY, "server-off")
    expect(createRegistration(deps).state.getState().status).toBe("unavailable")
    storage.set(STATUS_KEY, "on")
    expect(createRegistration(deps).state.getState().status).toBe("off")
  })

  test("a conflict means push is unavailable even without a reason", () => {
    expect(pushFailure(Object.assign(new Error(UNAVAILABLE), { status: 409 })).status).toBe("unavailable")
    expect(pushFailure(Object.assign(new Error(UNEXPLAINED), { status: 409 })).status).toBe("unavailable")
    expect(pushFailure(new Error(OFFLINE))).toEqual({ status: "error", detail: OFFLINE, failure: { kind: "unexpected", httpStatus: null } })
  })

  test("an endpoint callback after opting out never sends PUT", async () => {
    const { registration, requests, unregistered } = setup()
    const disabled = registration.setEnabled(false)
    await registration.registered(SUBSCRIPTION)
    await disabled
    expect(unregistered()).toBe(1)
    expect(requests.map(({ init }) => init?.method)).toEqual(["DELETE"])
  })

  test("a forgotten server ignores a pending key response and late endpoints", async () => {
    const { registration, deps, keys, unregistered } = setup()
    const key = Promise.withResolvers<Response>()
    const started = Promise.withResolvers<void>()
    deps.request = async (path) => {
      if (path === VAPID_PATH) { started.resolve(); return key.promise }
      return new Response(null, { status: 204 })
    }
    const starting = registration.start()
    await started.promise
    const forgetting = registration.forget()
    key.resolve(Response.json({ public_key: KEY }))
    await Promise.all([starting, forgetting, registration.registered(SUBSCRIPTION)])
    expect(keys).toEqual([])
    expect(unregistered()).toBe(1)
  })

  test("DELETE follows an in-flight PUT when notifications are turned off", async () => {
    const { registration, deps } = setup()
    const put = Promise.withResolvers<Response>()
    const started = Promise.withResolvers<void>()
    const methods: string[] = []
    deps.request = async (_path, init) => {
      methods.push(init!.method!)
      if (init?.method === "PUT") { started.resolve(); return put.promise }
      return new Response(null, { status: 204 })
    }
    const uploading = registration.registered(SUBSCRIPTION)
    await started.promise
    const disabling = registration.setEnabled(false)
    put.resolve(new Response(null, { status: 204 }))
    await Promise.all([uploading, disabling])
    expect(methods).toEqual(["PUT", "DELETE"])
    expect(registration.state.getState().status).toBe("off")
  })

  test("retries an offline deletion on the next app start, even when opted out", async () => {
    const { registration, deps, storage } = setup()
    deps.request = async () => { throw new Error(OFFLINE) }
    await registration.setEnabled(false)
    expect(storage.get(DELETE_KEY)).toBe("true")
    const requests: string[] = []
    deps.request = async (_path, init) => { requests.push(init!.method!); return new Response(null, { status: 204 }) }
    await createRegistration(deps).start()
    expect(requests).toEqual(["DELETE"])
    expect(storage.has(DELETE_KEY)).toBe(false)
  })

  test("unregistration removes the server subscription", async () => {
    const { registration, requests } = setup()
    await registration.unregistered()
    expect(requests[0]?.init?.method).toBe("DELETE")
    expect(registration.state.getState().status).toBe("off")
  })

  test("an old request failure cannot overwrite a later opt-out", async () => {
    const { registration, deps } = setup()
    const key = Promise.withResolvers<Response>()
    const started = Promise.withResolvers<void>()
    deps.request = async (path) => {
      if (path === VAPID_PATH) { started.resolve(); return key.promise }
      return new Response(null, { status: 204 })
    }
    const starting = registration.start()
    await started.promise
    const disabling = registration.setEnabled(false)
    key.reject(new Error(OFFLINE))
    await Promise.all([starting, disabling])
    expect(registration.state.getState().status).toBe("off")
  })

  test("changing distributor removes the old endpoint before registering the new one", async () => {
    const { registration, requests, unregistered, storage } = setup()
    await registration.resetDistributor()
    await registration.start()
    await registration.registered(SUBSCRIPTION)
    expect(requests.map(({ path, init }) => [path, init?.method])).toEqual([
      [PUSH_PATH, "DELETE"], [VAPID_PATH, undefined], [PUSH_PATH, "PUT"],
    ])
    expect(unregistered()).toBe(1)
    expect(storage.get(PREFERENCE_KEY)).toBe("true")
  })

  test("separate servers never share subscriptions or notification preferences", async () => {
    const first = setup()
    const second = setup()
    await first.registration.registered(SUBSCRIPTION)
    await second.registration.setEnabled(false)
    expect(first.registration.state.getState().status).toBe("on")
    expect(first.storage.get(PREFERENCE_KEY)).toBe("true")
    expect(second.requests.every(({ init }) => init?.method !== "PUT")).toBe(true)
  })

  test("Google that never answers says to let Play services run in the background", async () => {
    jest.useFakeTimers()
    const { registration, deps } = setup()
    deps.kind = () => "fcm"
    const registrations = countRegistrations(deps)
    await registration.start()
    for (let attempt = 0; attempt < REGISTRATION_RETRIES; attempt++) await registrations.after(ANSWER_WAIT_MS * 2 ** attempt)
    jest.advanceTimersByTime(ANSWER_WAIT_MS * 2 ** REGISTRATION_RETRIES)
    expect(registration.state.getState()).toMatchObject({ status: "error", detail: GOOGLE_NO_ANSWER, failure: { kind: "push-service-silent" } })
  })

  test.each([
    ["unifiedpush", "ACTION_REQUIRED", DISTRIBUTOR_REQUIRED, "no-distributor"],
    ["fcm", "ACTION_REQUIRED", GOOGLE_UNAVAILABLE, "no-distributor"],
    ["fcm", "GOOGLE:PHONE_REGISTRATION_ERROR", googleRefused("PHONE_REGISTRATION_ERROR"), "push-service"],
    ["fcm", "INTERNAL_ERROR", REGISTRATION_FAILED, "push-service"],
  ] as const)("a %s registration failing with %s says what to do", (kind, reason, detail, failure) => {
    const { registration, deps } = setup()
    deps.kind = () => kind
    registration.failed(reason)
    expect(registration.state.getState()).toMatchObject({ status: "error", detail, failure: { kind: failure } })
  })

  test("a first registration starts the phone's record at the server's newest alert", async () => {
    const { registration, deps } = setup()
    const record = alertRecord(deps, false)
    deps.request = async (path) => path === MISSED_PATH ? Response.json({ cursor: CURSOR, alerts: [] }) : new Response(null, { status: 204 })
    await registration.registered(SUBSCRIPTION)
    expect(await record.marked.promise).toEqual(["seed", GENERATION, CURSOR])
  })

  test("registering again at launch leaves a record that holds a cursor alone, so other servers' missed alerts still post", async () => {
    const { registration, deps, requests } = setup()
    const record = alertRecord(deps, true)
    await registration.registered(SUBSCRIPTION)
    await Promise.resolve()
    expect(requests.map(({ path }) => path)).not.toContain(MISSED_PATH)
    expect(record.marks).toEqual([])
  })

  test("acknowledging marks the server's alerts seen under the record it read first", async () => {
    const { registration, deps } = setup()
    const record = alertRecord(deps, true)
    deps.request = async () => Response.json({ cursor: CURSOR, alerts: [] })
    await registration.acknowledge()
    expect(record.marks).toEqual([["seen", GENERATION, CURSOR]])
  })

  test("an acknowledgement answered after push was turned off changes nothing", async () => {
    const { registration, deps } = setup()
    const record = alertRecord(deps, true)
    const answer = Promise.withResolvers<Response>()
    deps.request = (path) => path === MISSED_PATH ? answer.promise : Promise.resolve(new Response(null, { status: 204 }))
    const acknowledged = registration.acknowledge()
    await registration.setEnabled(false)
    answer.resolve(Response.json({ cursor: CURSOR, alerts: [] }))
    await acknowledged
    expect(record.marks).toEqual([])
  })

  test("a server too old to keep missed alerts leaves the phone's record alone", async () => {
    const { registration, deps } = setup()
    const record = alertRecord(deps, true)
    deps.request = async (path) => { if (path === MISSED_PATH) throw new Refused("Not Found", 404); return new Response(null, { status: 204 }) }
    expect(await registration.missedCursor()).toBeNull()
    await registration.acknowledge()
    expect(record.marks).toEqual([])
  })
})

/** A phone's alert record that notes each cursor handed to it, resolving `marked` at the first. */
function alertRecord(deps: RegistrationDeps, seeded: boolean) {
  const marks: [string, number, number][] = []
  const marked = Promise.withResolvers<[string, number, number]>()
  const mark = (kind: string) => (generation: number, cursor: number) => {
    marks.push([kind, generation, cursor])
    marked.resolve([kind, generation, cursor])
    return true
  }
  deps.alerts = { read: () => ({ generation: GENERATION, seeded }), seed: mark("seed"), seen: mark("seen") }
  return { marks, marked }
}
