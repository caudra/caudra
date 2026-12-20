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
/** The process that ran a session ended: only that chat loads again. */
export const SESSION_HOST_ENDED = "_caudra/session/hostEnded"
export const SESSION_DELIVERY = "_caudra/session/delivery"
/** Part of a session's turn was too long to route to the browser. */
export const SESSION_UNSHOWN = "_caudra/session/unshown"
/** What a restart cut off in a session no longer describes it: a run started. */
export const INTERRUPTION_ENDED = "_caudra/interruption/ended"
/** Asks the page to save what its editors of the files it names hold, before an agent call works on
 * them, and waits for the answer. */
export const EDITOR_SAVE = "_caudra/editor/save"
/** Asks the page to open an app's UI, from the agent's `apps.open`. */
export const APPS_OPEN = "_caudra/apps/open"
/** The client `_meta` flag of a page that opens apps' UIs when asked. */
export const CLIENT_APPS_OPEN = "caudra/appsOpen"
/** Asks the page to show a terminal in a computer, or its desktop, from the agent's `computer.open`. */
export const COMPUTERS_OPEN = "_caudra/computers/open"
/** The client `_meta` flag of a page that shows computers' terminals when asked. */
export const CLIENT_COMPUTERS_OPEN = "caudra/computersOpen"
/** The client `_meta` flag of a page that shows computers' desktops when asked. */
export const CLIENT_COMPUTER_DESKTOPS_OPEN = "caudra/computerDesktopsOpen"
/** The `view` of a computers open that shows the desktop: `DESKTOP_VIEW` in `caudra-acp/src/outbound.rs`. */
export const DESKTOP_VIEW = "desktop"
export const SUBAGENT_SPAWNED = "_caudra/subagent/spawned"
export const SUBAGENT_PROGRESS = "_caudra/subagent/progress"
export const SUBAGENT_FINISHED = "_caudra/subagent/finished"
export const SESSION_CLOSE = "session/close"
export const SESSION_DELETE = "session/delete"
export const CHILD_WORK_METHODS = [
  SUBAGENT_SPAWNED,
  SUBAGENT_PROGRESS,
  SUBAGENT_FINISHED,
] as const

/** What the page renders, so Caudra sends child work as `_caudra/*`, each
 * child's conversation on a session of its own, an MCP server's questions as
 * forms and the agent's own as `_caudra/question`, and each task's waiting
 * guidance, with the guidance it never read back; that its editors save
 * when asked; and that a session it starts without naming a mode opens in
 * the configured default. */
export const CLIENT_CAPABILITIES = {
  elicitation: { form: {} },
  _meta: {
    "caudra/childWork": true,
    "caudra/childSessions": true,
    "caudra/structuredOutput": 1,
    "caudra/planChoice": true,
    "caudra/taskQueue": true,
    "caudra/nativeQuestions": true,
    "caudra/editorSaves": true,
    "caudra/defaultMode": true,
  },
}

export const MODEL_OPTION = "model"
export const EFFORT_OPTION = "effort"
export const MODELS_LIST = "_caudra/models/list"
export const MODELS_CHANGED = "_caudra/models/changed"
export const MODE_OPTION = "mode"
export const MODE_PLAN = "plan"
export const MODE_BUILD = "build"
export type StartMode = typeof MODE_PLAN | typeof MODE_BUILD
export const SESSION_DEFAULTS = "_caudra/session/defaults"
export const PERMISSIONS_OPTION = "permissions"
export const STEER_DELIVERY = "steer"
