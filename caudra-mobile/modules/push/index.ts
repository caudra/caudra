import { requireOptionalNativeModule, type EventSubscription } from "expo-modules-core"

/** `google` is the FCM distributor built into this app; `unifiedpush` is a distributor app installed on the phone. */
export type PushChannelKind = "google" | "unifiedpush"

/** A push service the phone can deliver through now. */
export interface PushChannel {
  id: string
  name: string
  kind: PushChannelKind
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

/** A session this phone follows on one server, under the generation the server gave its follow. */
export interface LiveFollow {
  node: string
  session: string
  gen: number
}

/** A card the user unpinned or swiped away, still to be unfollowed on its server. */
export interface PendingUnfollow extends LiveFollow {
  instance: string
}

export interface LiveSettings {
  /** Whether a turn started from this phone shows a live card. */
  followTurns: boolean
  /** Whether the card leaves out todo text. */
  countsOnly: boolean
}

/** Whether Android may promote the card to a status bar chip: only Android 16 and later can. */
export type PromotionStatus = "allowed" | "blocked" | "unsupported"

export type PushEvent = { instance: string } & (
  | ({ type: "registered" } & Subscription)
  | { type: "failed"; reason: string }
  | { type: "unregistered" }
  | ({ type: "opened" } & OpenedNotification)
  | { type: "unfollowed"; node: string; session: string; gen: number }
  | { type: "followEnded"; node: string; session: string; gen: number }
  | { type: "probe"; probe: string }
)

/** This install's Web Push keys for one server, base64url: its P-256 public key, uncompressed, and that server's auth secret. */
export interface PushKeys {
  p256dh: string
  auth: string
}

/** What both platforms' modules do with a tapped notification. */
interface NotificationEvents {
  takeOpenedNotification(): OpenedNotification | null
  addListener(event: "onPushEvent", listener: (event: PushEvent) => void): EventSubscription
}

interface PushModule extends NotificationEvents {
  bindAnswers(instance: string, binding: string | null): void
  /** Google only with Play services and a build that holds it, then each installed distributor. */
  channels(): PushChannel[]
  useChannel(id: string | null): void
  /** Whether Android lets distributor `id` run unrestricted in the background; null for Google, which Play services runs. */
  channelBackground(id: string): boolean | null
  /** Opens Android's app info page of package `id`, where its battery use can be unrestricted. */
  openAppInfo(id: string): void
  /** Whether the user turned off the Sessions notification category. */
  sessionsChannelBlocked(): boolean
  openSessionsChannelSettings(): void
  registerInstance(vapid: string, instance: string): void
  unregisterInstance(instance: string): void
  subscriptionFor(instance: string): Subscription | null
  takeUnregistered(): string[]
  /** The probe of the last test push server `instance` sent that arrived, once. */
  takeProbe(instance: string): string | null
  /** Why the push service last refused to register server `instance`, once: a reason a `failed` event carries. */
  takeFailure(instance: string): string | null
  /** Tells the phone which server the app has on screen, whose alerts it then keeps out of the shade; null for none. */
  showServer(instance: string | null): void
  /** Server `instance`'s alert record: its generation, which forgetting the server raises, and whether it holds a cursor. */
  alertLedger(instance: string): { generation: number; seeded: boolean }
  /** Starts server `instance`'s record at `cursor` unless it holds one; false once the server was forgotten since `generation`. */
  seedAlerts(instance: string, generation: number, cursor: number): boolean
  /** Marks server `instance`'s alerts up to `cursor` handled, only while the app shows it and its record is still `generation`. */
  seenAlerts(instance: string, generation: number, cursor: number): boolean
  /** Whether the phone can fetch server `instance`'s missed alerts while the app is closed: only over a paired HTTPS address. */
  catchUpInBackground(instance: string): boolean
  notificationsAllowed(): boolean
  /** Lets live pushes of follow `gen` (or a newer one) show a card. */
  armFollow(instance: string, node: string, session: string, gen: number): void
  /** Forgets the follow and cancels its card. */
  disarmFollow(instance: string, node: string, session: string): void
  follows(instance: string): LiveFollow[]
  /** The unfollows still to send; each stays until `acknowledgeUnfollow` says its server took it. */
  pendingUnfollows(): PendingUnfollow[]
  acknowledgeUnfollow(instance: string, node: string, session: string, gen: number): void
  liveSettings(): LiveSettings
  setLiveSettings(followTurns: boolean, countsOnly: boolean): void
  promotionStatus(): PromotionStatus
  openPromotionSettings(): void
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
