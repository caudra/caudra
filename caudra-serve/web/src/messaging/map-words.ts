export const MAP_LABEL = "Messaging map"
export const MAP_MODES = "Map mode"
export const ROUTING_NOW = "Routing now"
export const MESSAGE_TRACE = "Message trace"
export const TRACE_HINT = "Open a message in Activity to trace where it went."
export const OPEN_ACTIVITY = "Open Activity"
export const SEARCH_MAP = "Search the map"
export const SEARCH_PLACEHOLDER = "Topic, session, group or machine"
export const FIT = "Fit to view"
export const RELAYOUT = "Lay out again"
export const LAYERS_LABEL = "Show on the map"
export const LAYER_NAMES = { patterns: "Wildcards", groups: "Groups", broadcasts: "Broadcasts", sleeping: "Sleeping agents" } as const
export const LEGEND_LABEL = "Legend"
export const LEGEND_ROUTING = ["Dashed: eligible by subscription, not delivered", "Boxes: sessions grouped by machine", "Barrels: groups, one worker per item"]
export const LEGEND_TRACE = ["Solid: an outcome the hub recorded", "Dashed: no outcome reported yet", "Direct messages skip topics"]
export const CANVAS_FAILED = "This browser could not draw the map. The list has the same routes and actions."
export const LOADING_MAP = "Loading the map…"
export const LIST_LABEL = "Map as a list"
export const DETAILS_LABEL = "Map details"
export const NOTHING_SELECTED = "Select a topic, session, group or link to see who can receive messages."
export const NO_MATCHES = "Nothing on the map matches."
export const SHOW_EVERYTHING = "Show everything"
export const FOCUS_HERE = "Focus the map here"
export const OFF_MAP = "This item is no longer on the map. Check the connection and your filters."
export const LINK = "Link"
export const CHANGE_MEMBERSHIP = "Change membership"
export const OPEN_TOPICS = "Open in Topics"
export const OPEN_PARTICIPANTS = "Open in Participants"
export const OPEN_WORK = "Open in Work"
export const OPEN_IN_ACTIVITY = "Open in Activity"
export const POST_TOPIC = "Post to topic"
export const SEND_DIRECT = "Message"
export const SEND_BROADCAST = "Broadcast"
export const SHOW_SESSIONS = "Show sessions"
export const HIDE_SESSIONS = "Collapse machine"
export const SCOPE_MACHINE = "Show only this machine"
export const SHOW_MORE = "Show more"
export const CLOSE_DETAILS = "Close details"
export const LOADING_TRACE = "Loading the trace…"
export const THREAD_LABEL = "Thread"
export const ELIGIBLE = "Eligible, not a delivery. Screening, inbound policy, budget and wake limits still decide."
export const RECORDED = "Recorded by the hub. Delivery says the conversation took the message in, not that anyone acted on it."
export const UNREPORTED = "No outcome reported yet."
export const NO_RECIPIENTS = "No recipients recorded"
export const NO_RECIPIENTS_DETAIL = "The history keeps no receipt or work for this message. It may predate receipts, or nothing matched when it was sent."
export const YOU = "You"
export const EMPTY_ROUTING = "No sessions, topics or groups on this hub yet."
export const BROADCASTS_BY_SPACE = "Every session that opts in gets each broadcast from its own space. Yours go to General."

export const KIND_NAMES = {
  machine: "Machine", member: "Session", topic: "Topic", pattern: "Wildcard", broadcast: "Broadcasts", group: "Group",
  sender: "Sender", recipient: "Recipient", work: "Work item", missing: "History", more: "Hidden",
} as const

export const DELIVERY_LABELS: Record<string, string> = {
  pending: "No report yet", queued: "Queued", held: "Held for review", delivered: "Delivered", consumed: "Consumed", refused: "Refused",
  rejected: "Rejected", rate_limited: "Rate limited", unavailable: "Unavailable", dropped: "Dropped", unknown: "Unknown",
}
export const WORK_LABELS: Record<string, string> = {
  pending: "Waiting for a worker", leased: "Claimed", pausing: "Pausing", paused: "Paused", completed: "Completed", failed: "Failed", cancelled: "Cancelled",
}

export const MEMBER_STATES = { live: "live", agent: "agent awake", sleeping: "sleeping", paused: "paused", unreachable: "machine offline" } as const

export const gone = (what: string) => `${what} is no longer in the hub's view.`
export const more = (count: number, what: string) => `+${count} ${what}`
export const counted = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`
export const outsideScope = (count: number) => `${counted(count, "more subscriber", "more subscribers")} on machines outside this view.`
export const skipped = (count: number) => `${count} skipped`
export const canvasLabel = (nodes: number, links: number) => `${MAP_LABEL}: ${counted(nodes, "item", "items")}, ${counted(links, "link", "links")}`
