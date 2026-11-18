import { describe, expect, test } from "bun:test"

import { APNS_REGISTER_PATH, apnsEnvironment, apnsSubscriber, PUSH_RELAY_ORIGIN, RELAY_FAILED, registerWithRelay, relayEndpoint, relayRequest, type RelayRegistration } from "./apns"

const INSTANCE = "server-1"
const TOKEN = "0a1b2c3d"
const TOPIC = "ai.caudra.app.debug"
const VAPID = "BAbc-_def"
const ENDPOINT = "https://push.caudra.ai/wp/handle"
const KEYS = { p256dh: "BPublic-Key_", auth: "auth-Secret_" }
const REGISTRATION: RelayRegistration = { token: TOKEN, topic: TOPIC, environment: "development", vapid: VAPID }

function relay(answer: Response) {
  const calls: { url: string; init?: RequestInit }[] = []
  const send = (async (url: string, init?: RequestInit) => {
    calls.push({ url, init })
    return answer
  }) as typeof fetch
  return { send, calls }
}

function native() {
  const forgotten: string[] = []
  return {
    forgotten,
    module: {
      topic: TOPIC,
      deviceToken: async () => TOKEN,
      subscriptionKeys: async (instance: string) => { expect(instance).toBe(INSTANCE); return KEYS },
      forgetInstance: (instance: string) => { forgotten.push(instance) },
    },
  }
}

describe("APNs relay", () => {
  test("posts the token, topic, environment and server key as JSON to the relay", () => {
    const [url, init] = relayRequest(REGISTRATION)
    expect(url).toBe(`${PUSH_RELAY_ORIGIN}${APNS_REGISTER_PATH}`)
    expect(init.method).toBe("POST")
    expect(init.headers).toEqual({ "Content-Type": "application/json" })
    expect(JSON.parse(String(init.body))).toEqual(REGISTRATION)
  })

  test("accepts only an HTTPS endpoint", () => {
    expect(relayEndpoint({ endpoint: ENDPOINT })).toBe(ENDPOINT)
    for (const answer of [{ endpoint: "http://push.caudra.ai/wp/handle" }, { endpoint: 1 }, {}, null]) {
      expect(() => relayEndpoint(answer)).toThrow(RELAY_FAILED)
    }
  })

  test("a refused or unreadable answer fails registration", async () => {
    await expect(registerWithRelay(relay(new Response(null, { status: 400 })).send, REGISTRATION)).rejects.toThrow(RELAY_FAILED)
    await expect(registerWithRelay(relay(new Response("not json")).send, REGISTRATION)).rejects.toThrow(RELAY_FAILED)
  })

  test("reads the environment app.config.ts passes, and falls back to production", () => {
    expect(apnsEnvironment("development")).toBe("development")
    expect(apnsEnvironment("production")).toBe("production")
    expect(apnsEnvironment(undefined)).toBe("production")
    expect(apnsEnvironment("sandbox")).toBe("production")
  })
})

describe("APNs subscriber", () => {
  test("registers the token with the server's key and subscribes with this install's keys", async () => {
    const { send, calls } = relay(Response.json({ endpoint: ENDPOINT }))
    const subscriber = apnsSubscriber(native().module, INSTANCE, "development", send)
    expect(subscriber.subscription()).toBeNull()
    await subscriber.register(VAPID)
    expect(JSON.parse(String(calls[0]?.init?.body))).toEqual(REGISTRATION)
    expect(subscriber.subscription()).toEqual({ endpoint: ENDPOINT, ...KEYS })
    expect(subscriber.kind()).toBe("apns")
  })

  test("a failed registration leaves no subscription behind", async () => {
    const answers = [Response.json({ endpoint: ENDPOINT }), new Response(null, { status: 502 })]
    const send = (async () => answers.shift()!) as unknown as typeof fetch
    const subscriber = apnsSubscriber(native().module, INSTANCE, "development", send)
    await subscriber.register(VAPID)
    await expect(subscriber.register(VAPID)).rejects.toThrow(RELAY_FAILED)
    expect(subscriber.subscription()).toBeNull()
  })

  test("unregistering forgets the server's keys and subscription", async () => {
    const phone = native()
    const subscriber = apnsSubscriber(phone.module, INSTANCE, "production", relay(Response.json({ endpoint: ENDPOINT })).send)
    await subscriber.register(VAPID)
    subscriber.unregister()
    expect(subscriber.subscription()).toBeNull()
    expect(phone.forgotten).toEqual([INSTANCE])
  })
})
