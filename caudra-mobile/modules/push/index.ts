import { requireOptionalNativeModule, type EventSubscription } from "expo-modules-core"

export interface Distributor {
  id: string
  name: string
  /** The FCM distributor built into this app, used when no other is installed. */
  embedded: boolean
  saved: boolean
}

/** What a server needs to send Web Push (RFC 8030/8291) to this phone. */
export interface Subscription {
  endpoint: string
  p256dh: string
  auth: string
}

export interface OpenedNotification {
  path: string
  instance: string
}

export type PushEvent = { instance: string } & (
  | ({ type: "registered" } & Subscription)
  | { type: "failed"; reason: string }
  | { type: "unregistered" }
  | ({ type: "opened" } & OpenedNotification)
)

/** This install's Web Push keys for one server, base64url: its P-256 public key, uncompressed, and that server's auth secret. */
export interface PushKeys {
  p256dh: string
  auth: string
}

/** What both platforms' modules do with a tapped or test notification. */
interface NotificationEvents {
  takeOpenedNotification(): OpenedNotification | null
  testNotification(instance: string): void
  addListener(event: "onPushEvent", listener: (event: PushEvent) => void): EventSubscription
}

interface PushModule extends NotificationEvents {
  distributors(): Distributor[]
  useDistributor(id: string | null): void
  useCurrentOrDefaultDistributor(): Promise<string | null>
  registerInstance(vapid: string, instance: string): void
  unregisterInstance(instance: string): void
  subscriptionFor(instance: string): Subscription | null
  takeUnregistered(): string[]
  pickDistributor(): Promise<string | null>
  notificationsAllowed(): boolean
}

/** iOS: APNs, which a relay turns into a Web Push endpoint. It only ever emits `opened` events. */
export interface ApplePushModule extends NotificationEvents {
  /** The app's bundle id, which APNs calls the topic. */
  readonly topic: string
  requestPermission(): Promise<boolean>
  notificationsAllowed(): Promise<boolean>
  /** The APNs device token, lowercase hex. */
  deviceToken(): Promise<string>
  subscriptionKeys(instance: string): Promise<PushKeys>
  /** Deletes server `instance`'s auth secret and its delivered notifications. */
  forgetInstance(instance: string): void
}

/** Android's UnifiedPush module; null elsewhere. */
export const push = requireOptionalNativeModule<PushModule>("CaudraPush")
/** iOS's APNs module; null elsewhere. */
export const applePush = requireOptionalNativeModule<ApplePushModule>("CaudraApplePush")
