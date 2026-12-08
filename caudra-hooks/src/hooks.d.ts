/**
 * A value from outside the script: peer text, model output, goal reasons or session
 * titles. Its string form is an opaque token, so `+`, template literals, `join`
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
  | "commission_finished"
  | "schedule";
type SessionStatus = "working" | "needs_input" | "idle";
type TurnOutcome = "completed" | "error" | "cancelled" | "max_turns";
type TurnErrorKind = "rate_limit" | "overloaded" | "auth" | "timeout" | "network" | "other";
type InputKind = "permission" | "question" | "plan" | "auth" | "plugin" | "messages" | "autopilot";
type GoalVerdict = "met" | "impossible" | "cleared" | "stalled";
type Audience = "direct" | "topic" | "broadcast";
type Admission = "queued" | "held";
type SenderKind = "session" | "hook" | "script";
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
  | { readonly kind: "user" | "background" | "goal" | "mailbox" | "autopilot" | "resume" }
  | { readonly kind: "hook"; readonly hook: string; readonly fire_id: string }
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
  readonly hooks: readonly string[];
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
  readonly sender_hook: string | null;
  readonly sender_label: Untrusted | null;
  readonly sender_title: Untrusted | null;
  readonly sender_cwd: Untrusted | null;
  readonly text: Untrusted;
  readonly reply_to: string | null;
  /** The topic thread a reply belongs to: the keys of its first message and of the message it answers. */
  readonly thread: { readonly root: string; readonly parent: string } | null;
  readonly admission: Admission;
  readonly delivery: "live" | "catch_up";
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

type HookEvent =
  | ArmedEvent
  | IdleEvent
  | NeedsInputEvent
  | GoalFinishedEvent
  | MessageReceivedEvent
  | WorkFinishedEvent
  | CommissionFinishedEvent
  | ScheduleEvent;

/** Set by the engine: `args` typed from `meta.args`, `event` from `meta.triggers`. */
declare const __inputs: unknown;

/**
 * What the hook remembers between firings: a JSON object. Mutate it; a completed or
 * skipped firing commits it, any other end discards the changes. Setting a key to `null`
 * removes it. Untrusted values keep their taint across firings.
 */
declare const state: Record<string, any>;

type Duration = string;

/**
 * A failure from the outside world, which `catch` sees: `kind` names it and `message` is
 * untrusted text.
 */
interface HookError extends Error {
  readonly name: "HookError";
  readonly kind:
    | "refused"
    | "rate_limited"
    | "unavailable"
    | "read_only"
    | "goal_active"
    | "goal_owned_by_autopilot"
    | "invalid_argument";
}

type Text = string | Untrusted;

interface MessageOptions {
  /** Shown to the model inside a framed, untrusted block. */
  attach?: unknown;
  /** `"settled"` (default) starts a turn once the session settles; `"guide"` joins a running one. */
  delivery?: "settled" | "guide";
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

/** A line in the hook's log. Free of charge. */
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

/** A label, or a label with what sets it apart. */
type DecisionLabel = string | { label: string; description?: string };

/**
 * A question in the OpenAI Decisions shape, all trusted text: the answer repeats its name and
 * labels, so untrusted text here stops the firing.
 */
type DecisionQuestion = {
  name: string;
  instructions: string | { question: string; focus?: string };
} & (
  | { type: "predicate" }
  | { type: "choice"; choices: DecisionLabel[] }
  /** 2 to 10 levels, low to high. */
  | { type: "score"; levels: DecisionLabel[] }
);

type DecisionAnswer =
  | { type: "predicate"; name: string; probability: number }
  | {
      type: "choice";
      name: string;
      choice: string;
      confidence: number;
      probabilities: { value: string; probability: number }[];
    }
  | {
      type: "score";
      name: string;
      score: number;
      confidence: number;
      probabilities: { value: number; label: string; probability: number }[];
    };

interface DecisionOptions {
  model?: string;
  /** How long a local engine's queue may hold the call, 10 s by default. */
  timeout_ms?: number;
}

/**
 * Answers every question about `input` with the session's decision engine, in one request. The
 * input may hold untrusted values, which go as their text; the answer holds none of it, so it is
 * trusted. Read `by_name[name]`. At most 8 `decide` and `rerank` calls per firing, which cost no
 * action; past that the firing stops. Without an engine it throws an `HookError` of kind
 * `unavailable`.
 */
declare function decide(
  input: unknown,
  questions: DecisionQuestion[],
  options?: DecisionOptions,
): Promise<{ answers: DecisionAnswer[]; by_name: Record<string, DecisionAnswer>; model: string }>;

/**
 * Ranks up to 256 strings or small objects against `query`, the need rather than keywords:
 * `[{ index, score }]`, best first, `score` the probability of relevance. The query and the
 * candidates may hold untrusted values. Counts with `decide` against the same limit.
 */
declare function rerank(
  query: Text,
  candidates: unknown[],
  options?: DecisionOptions & { threshold?: number; top_k?: number },
): Promise<{ index: number; score: number }[]>;

/** The firing's clock in the hook's time zone. */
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

/** Disarms the hook and ends the firing; `state` commits, and its queued messages still go. */
declare function done(reason: Text): never;
