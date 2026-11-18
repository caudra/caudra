/**
 * A value from outside the script: peer text, model output, goal reasons, workflow reports, HTTP
 * bodies, session titles. Its string form is an opaque token, so `+`, template literals, `join`
 * and `String()` keep it untrusted, and `message()` and `set_goal()` refuse text built from it.
 * Test it with its methods, never with `===`: compare with `equals()`.
 */
declare class Untrusted {
  private constructor();
  /** Characters of text, items of an array, keys of an object. */
  readonly length: number;
  isEmpty(): boolean;
  /** Equal to the text, number, bool or other untrusted value. */
  equals(other: string | number | boolean | null | Untrusted): boolean;
  /** Text has the substring, an array the string item, an object the key. */
  contains(needle: string | Untrusted): boolean;
  /** An object has the key, or an array the string item. */
  has(key: string | Untrusted): boolean;
  startsWith(prefix: string | Untrusted): boolean;
  endsWith(suffix: string | Untrusted): boolean;
  /** The character position of the first match, or -1. */
  indexOf(needle: string | Untrusted): number;
  /** Whether the regular expression (Rust `regex` syntax) matches anywhere. */
  matches(pattern: string): boolean;
  /** The choice the value equals, as the script's own string, or `null`. */
  oneOf<T extends string>(choices: readonly T[]): T | null;
  parseInt(): number | null;
  parseFloat(): number | null;
  /** The text parsed as JSON, still untrusted, or `null` when it does not parse. */
  parseJson(): Untrusted | null;
  /** The value when it is a JSON number, else `null`. */
  number(): number | null;
  /** The value when it is a JSON bool, else `null`. */
  bool(): boolean | null;
  /** Whether the value is JSON `null`, such as a missing field. */
  isNull(): boolean;
  kind(): "string" | "number" | "boolean" | "null" | "array" | "object";
  trim(): Untrusted;
  toLowerCase(): Untrusted;
  toUpperCase(): Untrusted;
  /** Characters from `start` to `end`, negative counting from the end. */
  slice(start?: number, end?: number): Untrusted;
  replace(from: string | Untrusted, to: string | Untrusted): Untrusted;
  split(separator: string | Untrusted): Untrusted[];
  /** An object's field; a missing field or a non-object gives an untrusted `null`. */
  get(key: string | Untrusted): Untrusted;
  /** An array's item, negative counting from the end; out of range gives an untrusted `null`. */
  at(index: number): Untrusted;
  keys(): Untrusted[];
  /** An array's items or an object's keys; `null` walks nothing. */
  [Symbol.iterator](): Iterator<Untrusted>;
}

type TriggerKind =
  | "armed"
  | "idle"
  | "needs_input"
  | "goal_finished"
  | "message_received"
  | "work_finished"
  | "workflow_finished"
  | "commission_finished"
  | "schedule";
type SessionStatus = "working" | "needs_input" | "idle";
type TurnOutcome = "completed" | "error" | "cancelled" | "max_turns";
type TurnErrorKind = "rate_limit" | "overloaded" | "auth" | "timeout" | "network" | "other";
type InputKind = "permission" | "question" | "plan" | "auth" | "plugin" | "messages" | "autopilot";
type GoalVerdict = "met" | "impossible" | "cleared" | "stalled";
type Audience = "direct" | "topic" | "broadcast";
type Admission = "queued" | "held";
type SenderKind = "session" | "automation" | "script";
type WorkState = "completed" | "failed" | "cancelled" | "paused";
type WorkOutcome = "completed" | "retry" | "failed" | "paused";
/** `deadline_exceeded` is a failure the hub declared when the deadline passed. */
type CommissionOutcome = "completed" | "failed" | "deadline_exceeded" | "declined" | "cancelled";
type PauseReason =
  | "completion_required"
  | "cancelled"
  | "turn_limit"
  | "turn_failed"
  | "session_closed"
  | "manual";
type WorkflowStatus = "completed" | "failed" | "cancelled" | "interrupted";

interface SessionView {
  readonly id: string;
  readonly title: Untrusted;
  readonly name: string | null;
  readonly mode: string;
  readonly status: SessionStatus;
  /** Unix seconds. */
  readonly status_since: number;
  readonly goal: { readonly condition: string; readonly evaluations: number } | null;
  /** Present only while autopilot is engaged. */
  readonly autopilot: { readonly owns_goal: boolean; readonly waiting: boolean } | null;
  readonly cost: number | null;
  readonly groups: readonly string[];
  readonly work: {
    readonly held: { readonly group: string; readonly work: string; readonly attempt: number; readonly max_attempts: number } | null;
    readonly paused: readonly { readonly group: string; readonly work: string; readonly pause_reason: PauseReason }[];
  };
}

interface EventBase {
  readonly fire_id: string;
  /** Unix seconds. */
  readonly at: number;
  readonly session: SessionView;
}

type StartedBy =
  | { readonly kind: "user" | "background" | "workflow" | "goal" | "mailbox" | "autopilot" | "resume" }
  | { readonly kind: "automation"; readonly automation: string; readonly fire_id: string }
  | {
      readonly kind: "peer";
      readonly message_id: string;
      readonly sender: string | null;
      readonly sender_kind: SenderKind;
      readonly audience: Audience;
      readonly topic: string | null;
    }
  | {
      readonly kind: "work";
      readonly group: string;
      readonly work: string;
      readonly attempt: number;
      readonly max_attempts: number;
      readonly message_id: string;
      readonly topic: string | null;
    };

interface ArmedEvent extends EventBase {
  readonly trigger: "armed";
  readonly reason: "launch" | "resume" | "manual" | "unpaused";
}

interface IdleEvent extends EventBase {
  readonly trigger: "idle";
  readonly outcome: TurnOutcome;
  readonly error_kind: TurnErrorKind | null;
  readonly error: Untrusted | null;
  readonly started_by: StartedBy;
  readonly automations: readonly string[];
  readonly runs: number;
  readonly busy_s: number;
  readonly cost: number | null;
  readonly work: readonly {
    readonly group: string;
    readonly work: string;
    readonly outcome: WorkOutcome;
    readonly pause_reason: PauseReason | null;
    readonly detail: Untrusted | null;
  }[];
  readonly last_response: Untrusted;
}

interface NeedsInputEvent extends EventBase {
  readonly trigger: "needs_input";
  readonly input: InputKind;
  /** The tool a permission prompt is for. */
  readonly tool: string | null;
  readonly waiting_s: number;
}

interface GoalFinishedEvent extends EventBase {
  readonly trigger: "goal_finished";
  readonly verdict: GoalVerdict;
  readonly condition: string;
  readonly reason: Untrusted;
  readonly evaluations: number;
  readonly duration_s: number;
  readonly cost: number | null;
  readonly autopilot: boolean;
}

interface MessageReceivedEvent extends EventBase {
  readonly trigger: "message_received";
  readonly message_id: string;
  readonly audience: Audience;
  readonly topic: string | null;
  readonly sender_kind: SenderKind;
  readonly sender: string | null;
  readonly sender_automation: string | null;
  readonly sender_label: Untrusted | null;
  readonly sender_title: Untrusted | null;
  readonly sender_cwd: Untrusted | null;
  readonly text: Untrusted;
  readonly reply_to: string | null;
  readonly admission: Admission;
  readonly delivery: "live" | "catch_up";
  readonly consumed: boolean;
}

interface WorkFinishedEvent extends EventBase {
  readonly trigger: "work_finished";
  readonly group: string;
  readonly work: string;
  readonly message_id: string;
  readonly topic: string | null;
  readonly state: WorkState;
  readonly attempts: number;
  readonly max_attempts: number;
  readonly member: string | null;
  readonly pause_reason: PauseReason | null;
  readonly detail: Untrusted | null;
}

interface WorkflowFinishedEvent extends EventBase {
  readonly trigger: "workflow_finished";
  readonly run_id: string;
  readonly name: string;
  readonly workflow: string;
  readonly status: WorkflowStatus;
  readonly report: Untrusted | null;
  readonly result: Untrusted | null;
  readonly error: Untrusted | null;
  readonly scratch_dir: string | null;
  readonly agents: number;
  readonly tokens: number;
}

/** A commission this session's agent requested finished, as the hub attests it. */
interface CommissionFinishedEvent extends EventBase {
  readonly trigger: "commission_finished";
  readonly commission: string;
  /** The assignee's `@name`. */
  readonly assignee: string | null;
  readonly state: CommissionOutcome;
  readonly result: Untrusted | null;
  readonly reason: Untrusted | null;
  readonly evidence: Untrusted[];
  readonly chain: string | null;
}

interface ScheduleEvent extends EventBase {
  readonly trigger: "schedule";
  /** Unix seconds. */
  readonly scheduled_for: number;
  readonly late_by_s: number;
}

type AutomationEvent =
  | ArmedEvent
  | IdleEvent
  | NeedsInputEvent
  | GoalFinishedEvent
  | MessageReceivedEvent
  | WorkFinishedEvent
  | WorkflowFinishedEvent
  | CommissionFinishedEvent
  | ScheduleEvent;

/** Set by the engine: `args` typed from `meta.args`, `event` from `meta.triggers`. */
declare const __inputs: unknown;

/**
 * What the automation remembers between firings: a JSON object. Mutate it; a completed, skipped
 * or released firing commits it, any other end discards the changes. Setting a key to `null`
 * removes it. Untrusted values keep their taint across firings.
 */
declare const state: Record<string, any>;

type Duration = string;

/**
 * A failure from the outside world, which `catch` sees: `kind` names it and `message` is
 * untrusted text.
 */
interface AutomationError extends Error {
  readonly name: "AutomationError";
  readonly kind:
    | "timeout"
    | "transport"
    | "refused"
    | "rate_limited"
    | "unavailable"
    | "unknown_recipient"
    | "group_full"
    | "read_only"
    | "no_reply_target"
    | "goal_active"
    | "goal_owned_by_autopilot"
    | "invalid_argument";
}

type Text = string | Untrusted;

interface MessageOptions {
  /** Shown to the model inside a framed, untrusted block. */
  attach?: unknown;
  /** `"next"` (default) starts a turn once the session settles; `"guide"` joins a running one. */
  delivery?: "next" | "guide";
  /** At most `"7d"`. */
  expires?: Duration;
}

/** Queues trusted text for this session's model. Untrusted text stops the firing. */
declare function message(text: string, options?: MessageOptions): Promise<void>;

interface GoalOptions {
  continuation_limit?: number;
  /** Replace an active goal instead of failing with `goal_active`. */
  replace?: boolean;
  expires?: Duration;
}

/** Sets the session goal from trusted text and queues its kickoff turn. */
declare function set_goal(condition: string, options?: GoalOptions): Promise<{ condition: string }>;

/** A desktop or terminal notification. */
declare function notify(text: Text): Promise<void>;

interface HttpRequest {
  method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "get" | "post" | "put" | "patch" | "delete";
  /** An origin listed in `meta.network`. Give `url` or `url_env`. */
  url?: Text;
  /** A variable in `meta.secrets` holding a secret URL. */
  url_env?: string;
  query?: Record<string, Text>;
  headers?: Record<string, Text>;
  /** A variable in `meta.secrets` sent as a bearer token. */
  bearer_env?: string;
  /** Header names, each with the variable in `meta.secrets` whose value is sent. */
  secret_headers?: Record<string, string>;
  /** Sent as JSON. Give `json` or `body`, not both. */
  json?: unknown;
  body?: Text;
  /** At most `"30s"`, the default. */
  timeout?: Duration;
}

/** Any status resolves; the body and its parsed JSON are untrusted. */
declare function http(request: HttpRequest): Promise<{ status: number; body: Untrusted; json: Untrusted | null }>;

type SendStatus = "queued" | "held" | "unknown";

interface SendReceipt {
  status: SendStatus;
  message_id: string;
  reason: string | null;
}

/** Answers the sender of the consumed message this firing handles. Needs `messaging.reply`. */
declare function reply(text: Text): Promise<SendReceipt>;

/** Sends to an `@name` listed in `messaging.send`. */
declare function send(to: string, text: Text, options?: { reply_to?: string }): Promise<SendReceipt>;

interface PublishReceipt {
  message_id: string;
  audience: Audience;
  recipients: {
    name: string;
    title: Untrusted;
    status: "queued" | "held" | "refused" | "unavailable" | "rate_limited" | "unknown";
    reason: string | null;
  }[];
  /** Matching sessions past the fan-out limit, which were not sent the message. */
  skipped: number;
  /** Work queued for consumer groups. Queued is not done. */
  queued: { group: string; work: string }[];
}

/** Publishes on a topic listed in `messaging.publish`. */
declare function publish(topic: string, text: Text): Promise<PublishReceipt>;

/** Publishes to every session; needs `"broadcast"` in `messaging.publish`. */
declare function broadcast(text: Text): Promise<PublishReceipt>;

/** Starts a workflow listed in `meta.workflows`. Its args are plain JSON. */
declare function start_workflow(
  name: string,
  args: unknown,
  options?: { agent_budget?: number },
): Promise<{ run_id: string; name: string }>;

/** Pauses this session's automations. This firing runs on to its end. */
declare function pause_automations(reason: Text): Promise<void>;

/** A line in the automation's log. Free of charge. */
declare function log(...parts: unknown[]): Promise<void>;

interface GitComparison {
  branch: Untrusted | null;
  head: string;
  base_head: string;
  ahead: number;
  behind: number;
  operation: "merge" | "rebase" | "cherry_pick" | "revert" | "bisect" | null;
}

/** Compares the current branch with a local branch, read-only. `null` outside a repository. */
declare function git_compare(base: Text): Promise<GitComparison | null>;

/** The firing's clock in the automation's time zone. */
declare function now(): {
  unix: number;
  iso: string;
  date: string;
  weekday: "mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun";
  hour: number;
  minute: number;
  tz: string;
};

/** Ends the firing at once; `state` commits. No `catch` or `finally` runs. */
declare function skip(reason: Text): never;

/** Hands the consumed message back to normal delivery and ends the firing; `state` commits. */
declare function release(reason: Text): never;

/** Marks the automation done (a one-shot disarms) and ends the firing; `state` commits. */
declare function done(reason: Text): never;
