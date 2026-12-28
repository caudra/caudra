import { ArrowLeftIcon, BanIcon, ClockIcon, CoinsIcon, HandIcon, HandshakeIcon, InboxIcon, MailWarningIcon, MailXIcon, MessagesSquareIcon, NavigationIcon, ShieldAlertIcon, UsersIcon, XIcon, type LucideIcon } from "lucide-react"
import { useEffect, useState, type ComponentProps } from "react"

import { DetailList, DetailRow } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { PanelHeader } from "#web/components/surfaces/panel-header"
import { StatusPill, type PillTone } from "#web/components/surfaces/status-pill"
import { Sticky } from "#web/components/surfaces/sticky"
import { useShell } from "#web/components/shell"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Sheet, SheetBody, SheetContent } from "#web/components/ui/sheet"
import { Textarea } from "#web/components/ui/textarea"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import type { PanelSheet } from "#web/devices/devices-panel"
import { formatTime } from "@/devices/text"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { InboxRefused, SCREENING_LABELS, STALE_REVIEW, type CommissionAction, type CommissionState, type CommissionView, type Decision, type HeldReview, type InboxItem, type InboxSummary, type ItemKind, type PausedWork, type SpentBudget, type WorkAction } from "@/inbox/api"
import { awaitsApproval, BUDGET_PUT_OFF, cancellable, COMMISSION_DECIDED, COMMISSION_DISMISSED, EMPTY_INBOX, guidable, HELD_DECIDED, isActionKind, itemKey, latestNote, MESSAGING_UNAVAILABLE, NO_COMMISSIONS, NO_PAUSED_WORK, PUT_OFF, RAISE_BUDGET, WORK_REVIEWED, parties, recipient, SECTIONS, sections, senderKind, senderName, STATE_LABELS, summaryCount, threadContext, watchable, why } from "@/inbox/model"
import type { SpaceId } from "@/spaces/api"
import { failureText, useApp } from "@/store"
import { blockedSessions } from "@/store/inbox"
import { CommissionGuide } from "#web/watch/commission-guide"
import { relativeTime } from "#web/workbench/source-control/graph/format"

export const INBOX_DETAIL = "What's waiting for you."
export const NEEDS_APPROVAL = "Needs approval"
export const OPEN_IN_MESSAGING = "Open in Agents and topics"
export const ALL_REVIEWS = "All reviews"
export const QUEUE_EMPTY = "Nothing of this kind waits on you now."
const QUEUES = "Review queues"
const REVIEW_COMMISSION_DETAIL = "Approve to let the assignee take it on, or reject it with a reason."
const ASKING: Record<Exclude<CommissionAction, "approve">, { title: string; detail: string; confirm: string }> = {
  reject: { title: "Reject commission", detail: "The request is declined, and its requester reads your reason.", confirm: "Reject" },
  cancel: { title: "Cancel commission", detail: "Work on it stops at once, and its requester reads your reason.", confirm: "Cancel commission" },
}
const COMMISSION_TONES: Record<CommissionState, PillTone> = {
  requested: "muted",
  accepted: "busy",
  in_progress: "busy",
  completed: "ok",
  failed: "error",
  declined: "error",
  cancelled: "muted",
}
const ITEM_ICONS: Record<ItemKind, LucideIcon> = {
  approval: HandIcon,
  budget: CoinsIcon,
  commission: HandshakeIcon,
  commission_failed: HandshakeIcon,
  work_review: UsersIcon,
  held: ShieldAlertIcon,
  queue_problem: MailWarningIcon,
  expired: ClockIcon,
  dead_lettered: MailXIcon,
}
type InboxFilter = "everything" | "commissions" | "work"
const FILTERS: Record<InboxFilter, string> = { everything: "All", commissions: "Commissions", work: "Paused" }
const isFilter = (value: string): value is InboxFilter => Object.hasOwn(FILTERS, value)

function Age({ ms, now }: { ms: number; now: number }) {
  return <span title={formatTime(ms)}>{relativeTime(ms / 1000, now)}</span>
}

function Dot() {
  return <span aria-hidden>·</span>
}

/** What a card asks of you, under what it says. */
function PrimaryAction({ testId, ...props }: { testId: string } & Omit<ComponentProps<typeof Button>, "size" | "className">) {
  return <Button size="sm" className="mt-2 self-start pointer-coarse:min-h-11" data-testid={testId} {...props} />
}

/**
 * Reviews the held message `item` on the machine holding it, then hands it the owner's decision.
 * It lives beside the list, so it stays open to say what happened once the decided item leaves.
 */
function ReviewHeld({ item, onClose }: { item: InboxItem | null; onClose: () => void }) {
  const reviewHeld = useApp((state) => state.reviewHeld)
  const decideHeld = useApp((state) => state.decideHeld)
  const refresh = useApp((state) => state.refresh)
  const [review, setReview] = useState<HeldReview | null>(null)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<string | null>(null)
  const returnFocus = useFocusReturn(item !== null)
  const row = item?.row ?? null
  const load = async (row: number) => {
    setReview(null)
    try {
      setReview(await reviewHeld(row))
    } catch (error) {
      setSaid(failureText(error, refresh))
    }
  }
  useEffect(() => {
    setSaid(null)
    setReview(null)
    if (row !== null) void load(row)
  }, [row])
  const openChange = (next: boolean) => {
    if (!next && !busy) onClose()
  }
  const decide = async (decision: Decision) => {
    if (review === null || row === null) return
    setBusy(true)
    setSaid(null)
    try {
      await decideHeld(row, review, decision)
      setSaid(HELD_DECIDED[decision])
      setReview(null)
    } catch (error) {
      setSaid(failureText(error, refresh))
      if (error instanceof InboxRefused && error.reason === STALE_REVIEW) await load(row)
    } finally {
      setBusy(false)
    }
  }
  return (
    <Dialog open={item !== null} onOpenChange={openChange}>
      <DialogContent className="sm:max-w-lg" showCloseButton={!busy} onCloseAutoFocus={returnFocus}>
        <DialogHeader>
          <DialogTitle>Review message</DialogTitle>
          <DialogDescription>The machine holding it decides with its own inbound policy.</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3 text-sm">
          {review && item && (
            <>
              <DetailList>
                <DetailRow name="From">{item.sender ? senderName(item.sender) : review.summary.sender_name}</DetailRow>
                <DetailRow name="To">{recipient(item)}</DetailRow>
                {item.sender?.thread_topic !== undefined && (
                  <DetailRow name="Thread" testId="held-thread">
                    {item.sender.thread_topic}
                  </DetailRow>
                )}
                <DetailRow name="Held because">{review.summary.reason}</DetailRow>
                {review.summary.screening && (
                  <DetailRow name="Screening" testId="held-screening">
                    {[SCREENING_LABELS[review.summary.screening.kind], ...review.summary.screening.details].join(" · ")}
                  </DetailRow>
                )}
              </DetailList>
              <p className="max-h-80 overflow-auto rounded-md border bg-muted/30 p-2 whitespace-pre-wrap break-words" data-testid="held-text">
                {review.text}
              </p>
            </>
          )}
          {said && (
            <p role="status" className="text-sm" data-testid="review-said">
              {said}
            </p>
          )}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" disabled={busy || review === null} onClick={() => void decide("reject")} data-testid="reject-held">
            Reject
          </Button>
          <Button disabled={busy || review === null} onClick={() => void decide("approve")} data-testid="approve-held">
            Approve
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/** A commission's whole request and who asked whom, with the owner's approval or rejection. */
function ReviewCommission({ commission, busy, onAct, onClose }: { commission: CommissionView | null; busy: boolean; onAct: (commission: CommissionView, action: Exclude<CommissionAction, "cancel">) => void; onClose: () => void }) {
  const returnFocus = useFocusReturn(commission !== null)
  const note = commission && latestNote(commission)
  return (
    <Dialog open={commission !== null} onOpenChange={(next) => !next && onClose()}>
      <DialogContent className="sm:max-w-lg" onCloseAutoFocus={returnFocus} data-testid="commission-review">
        <DialogHeader>
          <DialogTitle>Review commission</DialogTitle>
          <DialogDescription>{REVIEW_COMMISSION_DETAIL}</DialogDescription>
        </DialogHeader>
        {commission && (
          <DialogBody className="flex flex-col gap-3 text-sm">
            <DetailList>
              <DetailRow name="Parties">{parties(commission)}</DetailRow>
              <DetailRow name="Asked">{formatTime(commission.created_ms)}</DetailRow>
              {commission.deadline_ms !== null && <DetailRow name="Due">{formatTime(commission.deadline_ms)}</DetailRow>}
              {note && <DetailRow name="Note">{note}</DetailRow>}
            </DetailList>
            {commission.text && (
              <p className="max-h-80 overflow-auto rounded-md border bg-muted/30 p-2 whitespace-pre-wrap break-words" data-testid="commission-text">
                {commission.text}
              </p>
            )}
          </DialogBody>
        )}
        <DialogFooter>
          <Button variant="outline" disabled={busy || commission === null} onClick={() => commission && onAct(commission, "reject")} data-testid="reject-commission">
            Reject…
          </Button>
          <Button disabled={busy || commission === null} onClick={() => commission && onAct(commission, "approve")} data-testid="approve-commission">
            Approve
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export type Asked = { commission: CommissionView; action: Exclude<CommissionAction, "approve"> }

/** Asks why the owner rejects or cancels a commission, which its requester reads. */
export function AskReason({ asked, busy, onDecide, onClose }: { asked: Asked | null; busy: boolean; onDecide: (reason: string) => void; onClose: () => void }) {
  const [reason, setReason] = useState("")
  const returnFocus = useFocusReturn(asked !== null)
  useEffect(() => setReason(""), [asked])
  const asking = asked ? ASKING[asked.action] : null
  return (
    <Dialog open={asked !== null} onOpenChange={(next) => !next && !busy && onClose()}>
      <DialogContent className="sm:max-w-lg" showCloseButton={!busy} onCloseAutoFocus={returnFocus}>
        <DialogHeader>
          <DialogTitle>{asking?.title}</DialogTitle>
          <DialogDescription>{asking?.detail}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <Textarea aria-label="Reason" placeholder="Why" value={reason} disabled={busy} onChange={(event) => setReason(event.target.value)} data-testid="commission-reason" />
        </DialogBody>
        <DialogFooter>
          <Button disabled={busy || reason.trim() === ""} onClick={() => onDecide(reason.trim())} data-testid="confirm-commission">
            {asking?.confirm}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

type CommissionActions = { busy: boolean; onReview: (commission: CommissionView) => void; onCancel: (commission: CommissionView) => void; onDismiss?: (commission: CommissionView) => void }

function CommissionCard({ commission, now, busy, onReview, onCancel, onDismiss }: { commission: CommissionView; now: number } & CommissionActions) {
  const watchCommission = useApp((state) => state.watchCommission)
  const [guiding, setGuiding] = useState(false)
  const awaiting = awaitsApproval(commission)
  const note = latestNote(commission)
  const guideShown = guiding && guidable(commission)
  const actions: RowAction[] = [
    ...(guidable(commission) ? [{ label: guideShown ? "Hide guidance" : "Guide", icon: NavigationIcon, onSelect: () => setGuiding(!guiding), testId: "guide-commission" }] : []),
    ...(cancellable(commission) ? [{ label: "Cancel…", icon: BanIcon, destructive: true, disabled: busy, movesFocus: true, onSelect: () => onCancel(commission), testId: "cancel-commission" }] : []),
    ...(onDismiss ? [{ label: "Dismiss", icon: XIcon, disabled: busy, onSelect: () => onDismiss(commission), testId: "dismiss-commission" }] : []),
  ]
  return (
    <ListCard
      icon={HandshakeIcon}
      title={<span data-testid="commission-parties">{parties(commission)}</span>}
      data-testid="commission-item"
      data-state={commission.state}
      pills={
        awaiting ? (
          <StatusPill size="sm" tone="warn" icon={HandIcon} label={NEEDS_APPROVAL} />
        ) : (
          <StatusPill size="sm" tone={COMMISSION_TONES[commission.state]} live={commission.state === "in_progress"} label={STATE_LABELS[commission.state]} />
        )
      }
      meta={
        <>
          <Age ms={commission.created_ms} now={now} />
          {commission.deadline_ms !== null && (
            <>
              <Dot />
              <span data-testid="commission-deadline">Due {formatTime(commission.deadline_ms)}</span>
            </>
          )}
        </>
      }
      menu={actions.length > 0 && <RowMenu label={`Actions for ${parties(commission)}`} actions={actions} />}
    >
      {commission.text && <p className="mt-1 line-clamp-2 text-sm break-words whitespace-pre-wrap">{commission.text}</p>}
      {note && <p className="line-clamp-2 text-xs text-muted-foreground break-words" data-testid="commission-note">{note}</p>}
      {awaiting ? (
        <PrimaryAction disabled={busy} onClick={() => onReview(commission)} testId="review-commission">
          Review
        </PrimaryAction>
      ) : (
        watchable(commission) && (
          <PrimaryAction variant="outline" onClick={() => watchCommission(commission.id)} testId="watch-commission">
            Watch
          </PrimaryAction>
        )
      )}
      {guideShown && <div className="mt-2"><CommissionGuide commission={commission} /></div>}
    </ListCard>
  )
}

function RaiseBudget({ space }: { space: SpaceId }) {
  const { openBudget } = useShell()
  return <PrimaryAction onClick={() => openBudget(space)} testId="raise-budget">{RAISE_BUDGET}</PrimaryAction>
}

type ItemActions = { busy: boolean; onReview: (item: InboxItem) => void; onWork: (work: PausedWork, action: WorkAction) => void; onPutOff: (budget: SpentBudget) => void }

function ItemCard({ item, now, busy, onReview, onWork, onPutOff }: { item: InboxItem; now: number } & ItemActions) {
  const { work, budget } = item
  const reason = why(item)
  const sender = item.sender && [`From ${senderName(item.sender)}`, senderKind(item.sender), item.sender.sender_machine?.label].filter(Boolean).join(" · ")
  const thread = item.sender && threadContext(item.sender)
  return (
    <ListCard
      icon={ITEM_ICONS[item.kind]}
      title={<span data-testid="inbox-recipient">{recipient(item)}</span>}
      data-testid="inbox-item"
      data-kind={item.kind}
      meta={
        !budget && (
          <>
            <Age ms={item.created_ms} now={now} />
            {sender && (
              <>
                <Dot />
                <span className="break-all" data-testid="inbox-sender">{sender}</span>
              </>
            )}
          </>
        )
      }
      menu={work && <RowMenu label={`Actions for ${recipient(item)}`} actions={[{ label: "Cancel", icon: BanIcon, destructive: true, disabled: busy, onSelect: () => onWork(work, "cancel"), testId: "cancel-work" }]} />}
    >
      {thread && (
        <p className="mt-1 text-xs break-all text-muted-foreground" data-testid="inbox-thread">
          {thread}
        </p>
      )}
      {item.sender && <p className="mt-1 line-clamp-2 text-sm break-words whitespace-pre-wrap">{item.sender.text}</p>}
      {reason && (
        <p className="text-xs text-muted-foreground" data-testid="inbox-reason">
          {reason}
        </p>
      )}
      {item.kind === "held" && item.row !== null && (
        <PrimaryAction onClick={() => onReview(item)} testId="review-held">
          Review
        </PrimaryAction>
      )}
      {work && (
        <PrimaryAction disabled={busy} onClick={() => onWork(work, "retry")} testId="retry-work">
          Retry
        </PrimaryAction>
      )}
      {budget && (
        <div className="flex flex-wrap gap-x-2">
          <RaiseBudget space={budget.space} />
          <PrimaryAction variant="outline" disabled={busy} onClick={() => onPutOff(budget)} testId="put-off-budget">
            {PUT_OFF[budget.per]}
          </PrimaryAction>
        </div>
      )}
    </ListCard>
  )
}

/** A way into each queue the owner acts on that holds anything, with how many wait in it in all, so one past the
 * inbox's first page is still a click away. */
function QueueShortcuts({ summary, onOpen }: { summary: InboxSummary | null; onOpen: (kind: ItemKind) => void }) {
  if (summary === null) return null
  const queues = SECTIONS.flatMap(({ kind, title }) => {
    const count = isActionKind(kind) ? summaryCount(summary, kind) : 0
    return count > 0 ? [{ kind, title, count }] : []
  })
  if (queues.length === 0) return null
  return (
    <nav aria-label={QUEUES} className="flex flex-wrap gap-2" data-testid="inbox-queues">
      {queues.map(({ kind, title, count }) => (
        <Button key={kind} variant="outline" size="sm" className="pointer-coarse:min-h-11" aria-label={`${title}: ${count}`} onClick={() => onOpen(kind)} data-testid={`inbox-queue-${kind}`}>
          {title}
          <span className="text-muted-foreground tabular-nums">{count}</span>
        </Button>
      ))}
    </nav>
  )
}

/** The Inbox sheet's review, opening on `initialKind`'s own queue when it names one. */
export function InboxList({ initialKind }: { initialKind?: ItemKind }) {
  const [kind, setKind] = useState<ItemKind | null>(initialKind ?? null)
  return (
    <SheetBody className="flex flex-col gap-4">
      <InboxReview kind={kind} onKind={setKind} />
    </SheetBody>
  )
}

/** What waits on the owner's decision, with its filters, pages and the dialogs that decide it, for the Inbox sheet and
 * the Messaging page alike. With a `kind` it shows only that kind's own queue, paged by the hub, and a way back to all
 * of them. */
export function InboxReview({ kind, onKind }: { kind: ItemKind | null; onKind: (kind: ItemKind | null) => void }) {
  const general = useApp((state) => state.inboxListing)
  const queue = useApp((state) => (kind === null ? null : (state.inboxQueues[kind] ?? null)))
  const summary = useApp((state) => state.inboxSummary)
  const moreQueue = useApp((state) => state.moreInboxQueue)
  const commissions = useApp((state) => state.commissionListing)
  const error = useApp((state) => state.inboxError)
  const more = useApp((state) => state.moreInbox)
  const moreCommissions = useApp((state) => state.moreCommissions)
  const refreshCommissions = useApp((state) => state.refreshCommissions)
  const decideCommission = useApp((state) => state.decideCommission)
  const reviewWork = useApp((state) => state.reviewWork)
  const putOffBudget = useApp((state) => state.putOffBudget)
  const dismissCommission = useApp((state) => state.dismissCommission)
  const refresh = useApp((state) => state.refresh)
  const [reviewing, setReviewing] = useState<InboxItem | null>(null)
  const [reviewingCommission, setReviewingCommission] = useState<CommissionView | null>(null)
  const [chosen, setFilter] = useState<InboxFilter>("everything")
  const [asked, setAsked] = useState<Asked | null>(null)
  const [busy, setBusy] = useState(false)
  const [said, setSaid] = useState<string | null>(null)
  const now = Date.now()
  useFollowedInbox(kind !== null, kind ?? undefined)
  const listing = kind === null ? general : queue
  const filter = kind === null ? chosen : "everything"
  const focus = (next: ItemKind | null) => {
    setSaid(null)
    onKind(next)
  }
  const choose = (value: string) => {
    if (!isFilter(value)) return
    setFilter(value)
    setSaid(null)
    if (value === "commissions") void refreshCommissions()
  }
  const run = async (task: () => Promise<void>, done: string) => {
    setBusy(true)
    setSaid(null)
    try {
      await task()
      setSaid(done)
    } catch (error) {
      setSaid(failureText(error, refresh))
    } finally {
      setBusy(false)
    }
  }
  const decide = (commission: CommissionView, action: CommissionAction, reason?: string) =>
    run(async () => {
      await decideCommission(commission, action, reason)
      setAsked(null)
    }, COMMISSION_DECIDED[action])
  const act = (commission: CommissionView, action: CommissionAction) => {
    setReviewingCommission(null)
    if (action === "approve") void decide(commission, action)
    else setAsked({ commission, action })
  }
  const commissionCard = (commission: CommissionView, dismissible = false) => (
    <CommissionCard
      key={commission.id}
      commission={commission}
      now={now}
      busy={busy}
      onReview={setReviewingCommission}
      onCancel={(running) => act(running, "cancel")}
      onDismiss={dismissible ? (failed) => void run(() => dismissCommission(failed), COMMISSION_DISMISSED) : undefined}
    />
  )
  const matches = (section: ItemKind) => (kind === null ? filter === "everything" || section === "work_review" : section === kind)
  const shown = listing?.kind === "listed" ? sections(listing.items, listing.more).filter((section) => matches(section.kind)) : []
  return (
    <>
      {kind !== null && (
        <Button variant="ghost" size="sm" className="self-start pointer-coarse:min-h-11" onClick={() => focus(null)} data-testid="inbox-all-reviews">
          <ArrowLeftIcon />
          {ALL_REVIEWS}
        </Button>
      )}
      {kind === null && listing?.kind === "listed" && (
        <ToggleGroup type="single" aria-label="Show" variant="outline" spacing={0} value={filter} onValueChange={choose} className="self-start">
          {Object.entries(FILTERS).map(([value, label]) => (
            <ToggleGroupItem key={value} value={value} className="px-3 text-muted-foreground data-[state=on]:bg-foreground/15 data-[state=on]:text-foreground" data-testid={`inbox-filter-${value}`}>
              {label}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      )}
      {kind === null && filter === "everything" && <QueueShortcuts summary={summary} onOpen={focus} />}
      {error && <Notice tone="danger" role="alert" data-testid="inbox-error">{error}</Notice>}
      {said && (
        <p role="status" className="text-sm" data-testid="commission-said">
          {said}
        </p>
      )}
      {listing?.kind === "unavailable" && <EmptyState icon={InboxIcon}>{MESSAGING_UNAVAILABLE}</EmptyState>}
      {filter === "everything" && listing?.kind === "listed" && shown.length === 0 && <EmptyState icon={InboxIcon}>{kind === null ? EMPTY_INBOX : QUEUE_EMPTY}</EmptyState>}
      {filter === "work" && listing?.kind === "listed" && shown.length === 0 && <EmptyState icon={UsersIcon}>{NO_PAUSED_WORK}</EmptyState>}
      {filter !== "commissions" &&
        shown.map((section) => (
          <section key={section.kind} className="flex flex-col gap-2" data-testid="inbox-section" data-kind={section.kind}>
            <Sticky className="-mx-4 -my-1 px-4 py-1">
              <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{section.title}</h3>
            </Sticky>
            <ul className="flex flex-col gap-2">
              {section.items.map((item) =>
                item.commission ? commissionCard(item.commission, item.kind === "commission_failed") : <ItemCard key={itemKey(item)} item={item} now={now} busy={busy} onReview={setReviewing} onWork={(paused, action) => void run(() => reviewWork(paused, action), WORK_REVIEWED[action])} onPutOff={(budget) => void run(() => putOffBudget(budget.space), BUDGET_PUT_OFF)} />,
              )}
            </ul>
            {section.unlisted && (
              <p className="text-xs text-muted-foreground" data-testid="inbox-unlisted">
                {section.unlisted}
              </p>
            )}
          </section>
        ))}
      {filter === "everything" && listing?.kind === "listed" && listing.next !== null && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => void (kind === null ? more() : moreQueue(kind))} data-testid="inbox-more">
          Show more
        </Button>
      )}
      {filter === "commissions" && commissions?.items.length === 0 && <EmptyState icon={HandshakeIcon}>{NO_COMMISSIONS}</EmptyState>}
      {filter === "commissions" && commissions && commissions.items.length > 0 && (
        <ul className="flex flex-col gap-2" data-testid="commission-list">
          {commissions.items.map((commission) => commissionCard(commission))}
        </ul>
      )}
      {filter === "commissions" && commissions?.next != null && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => void moreCommissions()} data-testid="commissions-more">
          Show more
        </Button>
      )}
      <ReviewHeld item={reviewing} onClose={() => setReviewing(null)} />
      <ReviewCommission commission={reviewingCommission} busy={busy} onAct={act} onClose={() => setReviewingCommission(null)} />
      <AskReason asked={asked} busy={busy} onDecide={(reason) => asked && void decide(asked.commission, asked.action, reason)} onClose={() => setAsked(null)} />
    </>
  )
}

/** Reads the inbox, or only `kind`'s queue, while `open`: as it opens, as the hub says it changed, and as a session
 * starts or stops waiting. */
export function useFollowedInbox(open: boolean, kind?: ItemKind) {
  const refresh = useApp((state) => state.refreshInbox)
  const refreshQueue = useApp((state) => state.refreshInboxQueue)
  const follow = useApp((state) => state.followInbox)
  const blocked = useApp(blockedSessions)
  useEffect(() => {
    if (open) return follow(kind)
  }, [open, follow, kind])
  useEffect(() => {
    if (open) void (kind === undefined ? refresh() : refreshQueue(kind))
  }, [open, refresh, refreshQueue, kind, blocked])
}

/** The mail waiting on the hub's owner, read fresh as it opens and again as the hub says it changed. The Messaging page
 * shows the same beside the owner's conversations, which `openMessaging` goes to. */
export function InboxPanel({ open, onOpenChange, onCloseAutoFocus, openMessaging, initialKind }: PanelSheet & { openMessaging: () => void; initialKind?: ItemKind }) {
  useFollowedInbox(open)
  const listed = useApp((state) => state.inboxListing?.kind === "listed")
  const action = listed && (
    <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={openMessaging} data-testid="inbox-open-messaging">
      <MessagesSquareIcon />
      {OPEN_IN_MESSAGING}
    </Button>
  )
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <PanelHeader title="Inbox" description={INBOX_DETAIL} actions={action} />
        <InboxList key={initialKind} initialKind={initialKind} />
      </SheetContent>
    </Sheet>
  )
}
