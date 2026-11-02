/** Where and how the page speaks ACP to `caudra serve`. */
export const ACP_PATH = "/api/acp"
export const TICKET_PATH = "/api/acp/ticket"
export const ACP_PROTOCOL = "caudra.acp"
/** The ticket rides as a second subprotocol, never in the URL. */
export const TICKET_PROTOCOL_PREFIX = "caudra.ticket."

/** Caudra's extension notifications the chat reads. */
export const TURN_STARTED = "_caudra/turn/started"
export const TURN_ENDED = "_caudra/turn/ended"
export const REQUEST_RESOLVED = "_caudra/request/resolved"
export const REQUEST_REFUSED = "_caudra/request/refused"
export const SESSION_CLOSED = "_caudra/session/closed"
/** Part of a session's turn was too long to route to the browser. */
export const SESSION_UNSHOWN = "_caudra/session/unshown"
/** What a restart cut off in a session no longer describes it: a run started. */
export const INTERRUPTION_ENDED = "_caudra/interruption/ended"
export const SUBAGENT_SPAWNED = "_caudra/subagent/spawned"
export const SUBAGENT_PROGRESS = "_caudra/subagent/progress"
export const SUBAGENT_FINISHED = "_caudra/subagent/finished"
/** Caudra's request that replays a stored session without opening it, and with `follow` shows what
 * the process holding it does next. */
export const SESSION_READ = "_caudra/session/read"
/** Stops following a session read with `follow`. */
export const SESSION_UNFOLLOW = "_caudra/session/unfollow"
export const SESSION_CLOSE = "session/close"
export const CHILD_WORK_METHODS = [
  SUBAGENT_SPAWNED,
  SUBAGENT_PROGRESS,
  SUBAGENT_FINISHED,
] as const

/** What the page renders, so Caudra sends child work as `_caudra/*` and
 * questions as forms. */
export const CLIENT_CAPABILITIES = {
  elicitation: { form: {} },
  _meta: { "caudra/childWork": true, "caudra/structuredOutput": 1 },
}

export const MODEL_OPTION = "model"
export const EFFORT_OPTION = "effort"
export const MODELS_LIST = "_caudra/models/list"
export const MODELS_CHANGED = "_caudra/models/changed"
export const MODE_OPTION = "mode"
export const PERMISSIONS_OPTION = "permissions"
export const STEER_DELIVERY = "steer"
