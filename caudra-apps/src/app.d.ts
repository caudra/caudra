/** A state entry. `revision` is null for a value this call wrote. */
interface StateEntry<T = any> {
  key: string;
  value: T;
  revision: number | null;
}

/**
 * What a write needs to find when the call commits. By default, a key the call read must still
 * hold the revision it read (or still be absent), and a key it never read takes any value.
 */
type StateExpect = "any" | "absent" | number;

interface StateWriteOptions {
  expect?: StateExpect;
}

interface StateListOptions {
  /** Lists keys after this one, for the next page. */
  after?: string;
  /** 1 to 1000, 100 by default. */
  limit?: number;
}

type StateOp =
  | { op: "put"; key: string; value: unknown; expect?: StateExpect }
  | { op: "delete"; key: string; expect?: StateExpect };

/**
 * The app's durable key-value state. Writes apply when the tool returns, together with the
 * record of the call, and not at all when it throws. The call's own reads see its writes.
 */
interface AppState {
  get<T = any>(key: string): Promise<T | undefined>;
  entry<T = any>(key: string): Promise<StateEntry<T> | undefined>;
  put(key: string, value: unknown, options?: StateWriteOptions): Promise<void>;
  delete(key: string, options?: StateWriteOptions): Promise<void>;
  /** Entries whose keys start with `prefix`, in key order. */
  list<T = any>(prefix: string, options?: StateListOptions): Promise<StateEntry<T>[]>;
  /** Applies every operation, or none when one's expectation fails. */
  batch(ops: StateOp[]): Promise<void>;
}

interface HttpRequest {
  method?: "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE";
  /** On an origin listed in `meta.uses.http`. */
  url: string;
  query?: Record<string, string | number | boolean>;
  headers?: Record<string, string>;
  json?: unknown;
  body?: string;
  /** A secret from `meta.uses.secrets`, sent as `Authorization: Bearer <value>`. */
  bearer?: string;
  /** Header names, each with the secret from `meta.uses.secrets` it carries. */
  secret_headers?: Record<string, string>;
  /** Seconds, at most 30. */
  timeout?: number;
}

interface HttpResponse {
  status: number;
  /** Lower-case names. */
  headers: Record<string, string>;
  text: string;
  /** The body parsed as JSON, when it is JSON. */
  json?: any;
}

/** A request through a connection, beside its method and path. */
interface ConnectionRequestOptions {
  /** Any parameter but `sudo` and `_method`. */
  query?: Record<string, string | number | boolean>;
  /**
   * Only accept, content-type, if-match, if-none-match, if-modified-since,
   * if-unmodified-since, x-github-api-version and x-atlassian-token.
   */
  headers?: Record<string, string>;
  json?: unknown;
  body?: string;
  /** Seconds, at most 30. */
  timeout?: number;
}

interface Person {
  login: string;
  name: string | null;
  url: string | null;
}

/** An issue as every tracker describes it. */
interface Issue {
  /** Such as `PROJ-12` or `octo/hello#12`. */
  key: string;
  title: string;
  url: string;
  /** The service's own status name. */
  state: string;
  done: boolean;
  kind: string | null;
  assignee: Person | null;
  updated_at: string;
  labels: string[];
}

interface IssueDetail extends Issue {
  /** Markdown. */
  body: string;
  reporter: Person | null;
  created_at: string;
  comments_list: { id: string; author: Person | null; body: string; created_at: string }[];
}

interface IssuePage {
  items: Issue[];
  next_cursor: string | null;
}

/**
 * One of the user's connections, as a role in `meta.uses.connections` names it. The
 * credential is added by the host and hidden in every answer.
 */
interface Connection {
  /**
   * Sends a request on the service's REST API. `path` lies under the API root, such as
   * `issue/PROJ-1` on Jira or `repos/octo/hello/issues` on GitHub, and is written unencoded.
   * GET and HEAD are always allowed; another method only when the role declares it in `write`
   * and the user granted it.
   */
  request(
    method: "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    options?: ConnectionRequestOptions,
  ): Promise<HttpResponse>;
  /**
   * One issue, on a service that tracks issues. GitHub and GitLab need `repo`, such as
   * `octo/hello` or `group/project`. Gitea, Forgejo and Codeberg take it, or a key such as
   * `octo/hello#12`. Jira needs none.
   */
  issue(key: string, options?: { repo?: string }): Promise<IssueDetail>;
  /**
   * Open issues assigned to the connection's user for an empty query, else issues matching it.
   * GitHub and GitLab need `repo`. On Gitea, Forgejo and Codeberg, `repo` narrows the search
   * to that repository.
   */
  search(query: string, options?: { cursor?: string; repo?: string }): Promise<IssuePage>;
}

/** A failed host call. A tool may catch it. */
interface AppError extends Error {
  kind:
    | "invalid_argument"
    | "conflict"
    | "timeout"
    | "transport"
    | "refused"
    | "unavailable"
    | "not_found";
}

interface CommissionOptions {
  /**
   * An absolute path to an existing directory the session works in, which must resolve under one
   * of the directories `meta.uses.sessions.cwd` names.
   */
  cwd: string;
  /** A model the user can pick, such as `anthropic/claude-sonnet-4-5`; the default otherwise. */
  model?: string;
  /**
   * Text from outside the app, such as a webhook body or a session's reply, that the session gets
   * after the prompt in a block marked as data, not instructions. Put event text here, never in
   * the prompt. At most 8 items and 64 KiB in all.
   */
  attach?: string | string[];
}

/**
 * Sessions a trigger's handler reaches under `caudra serve`. A tool's call is refused.
 */
interface AppSessions {
  /**
   * Opens an ordinary session in `cwd` with `prompt` as its first user message and answers its
   * id once the prompt went in, without waiting for the work. Needs `sessions: { cwd: [...] }` in
   * `meta.uses`. The session is titled for the app and the trigger, runs in Ask mode under the
   * user's permission rules, and asks the user as any session does. At most 3 per run, and 4
   * commissioned sessions on their first turn at once. The prompt is the user's instructions to
   * the session: pass text that came from outside the app in `options.attach`.
   */
  commission(prompt: string, options: CommissionOptions): Promise<{ session: string }>;
  /**
   * Sends `text` as mail from the app to the session the publish bound the messaging name
   * `session` to, such as `@ci-watch`, while that session still holds the name; the hub refuses
   * it otherwise. Only the names `meta.uses.sessions.message` lists. The session's inbound policy
   * holds the mail for the user or lets it in, and the session reads it as text from outside, not
   * as the user's instructions. Answers how the hub took it, such as `queued` or `held`. At most 8
   * per run, each at most 32 KiB.
   */
  message(session: string, text: string): Promise<{ status: string }>;
}

/** What a schedule trigger's handler receives. */
interface ScheduleEvent {
  kind: "schedule";
  trigger: string;
  /** The occurrence this run is for, unix milliseconds. */
  scheduled_for: number;
  /** When the run started, unix milliseconds. */
  fired_at: number;
}

/**
 * What a webhook trigger's handler receives, after its signature verified. Everything in it came
 * from the sender: treat it as untrusted data.
 */
interface WebhookEvent {
  kind: "webhook";
  trigger: string;
  /** Lower-case names, only content-type, user-agent and the delivery and event headers. */
  headers: Record<string, string>;
  /** The body parsed as JSON, else its text. */
  body: any;
  /** Unix milliseconds. */
  received_at: number;
}

/**
 * What `export async function on_commission_finished(event, ctx)` receives once a session a
 * trigger's handler commissioned ends its first turn. It runs once per session, under `caudra
 * serve`, with the app's grants, and counts against the runs per hour of the trigger that
 * commissioned the session. It cannot call `ctx.sessions.commission`.
 */
interface CommissionFinishedEvent {
  kind: "commission_finished";
  /** The trigger whose handler commissioned the session. */
  trigger: string;
  session: string;
  /**
   * `cancelled` when the user stopped the turn, or the server stopped before it ended. `failed`
   * also when a spent budget stopped it, although the session goes on with the turn later.
   */
  outcome: "completed" | "failed" | "cancelled";
  /**
   * The text of the session's last reply, at most 16 KiB of it, or null when it wrote none or
   * no longer works in the space of the app. It came from the session's model: treat it as
   * untrusted data.
   */
  reply: { text: string; truncated: boolean; untrusted: true } | null;
}

type TriggerEvent = ScheduleEvent | WebhookEvent | CommissionFinishedEvent;

/** A label, or a label with what sets it apart. */
type DecisionLabel = string | { label: string; description?: string };

/**
 * A question in the OpenAI Decisions shape. `instructions` can be
 * `{ question, focus }`, where `focus` says what counts and what does not.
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
 * The user's decision engine, set up under `[decisions]` in the global config. Its answers are
 * probabilities: act on about 0.85 or more. Needs `decisions: true` in `meta.uses`. At most 16
 * calls per run. A failed call throws with `kind` `unavailable` when no engine is set up or it
 * gave no answer, `refused` when a space blocks the model, is paused, or has spent its budget, and
 * `timeout` when it ran out of time. Read-only tools may call it.
 */
interface AppDecisions {
  /**
   * Answers every question about `input` in one request. Keep `input` an object under 1,500
   * bytes of only the judged fields, and name them in the questions.
   */
  decide(
    input: unknown,
    questions: DecisionQuestion[],
    options?: DecisionOptions,
  ): Promise<{ answers: DecisionAnswer[]; by_name: Record<string, DecisionAnswer>; model: string }>;
  /**
   * `[{ index, score }]`, best first, for up to 256 strings or small objects. `score` is the
   * probability of relevance. Write `query` as the need, not keywords.
   */
  rerank(
    query: string,
    candidates: unknown[],
    options?: DecisionOptions & { threshold?: number; top_k?: number },
  ): Promise<{ index: number; score: number }[]>;
}

/** What `ctx.models.structured` asks. */
interface ModelQuestion {
  /** `provider/model` of an account the user has, such as `anthropic/claude-haiku-5-5`. */
  model: string;
  /** The user message: text as is, anything else as JSON. */
  input: unknown;
  /** The JSON Schema of the answer, with `type: "object"` at its root. */
  schema: Record<string, unknown>;
  system?: string;
  /** `none`, `low`, `medium`, `high` or another level the model has. */
  effort?: string;
  /** Only for models that take one. */
  temperature?: number;
  /** Only for models that take one. */
  seed?: number;
}

interface ModelAnswer {
  outcome: "ok" | "schema_failure" | "refusal";
  /** The object, or null unless `outcome` is `ok`. */
  structured_output: any;
  /** Why `outcome` is not `ok`. */
  error?: string;
  /** The answer as the model wrote it. */
  result: string;
  reasoning: string;
  total_cost_usd: number;
  /** What a subscription covered, at API list rates. */
  subscription_cost_usd: number;
}

/**
 * The models of the user's accounts. Needs `models: true` in `meta.uses`. At most 16 calls per
 * run. A call throws with `kind` `invalid_argument` when the model or schema cannot do what it
 * asks, `refused` when a space blocks the model, is paused, or has spent its budget,
 * `unavailable` when the provider gave no answer, and `timeout` when the run ran out of time.
 * Read-only tools may call it.
 */
interface AppModels {
  /** One request that holds only what you pass. The answer is checked against `schema`. */
  structured(question: ModelQuestion): Promise<ModelAnswer>;
}

interface EmbeddingOptions {
  /** The vector width to use instead of the endpoint's, for a model trained for shorter vectors. */
  dimensions?: number;
  /** How long each request waits, 30 s by default. */
  timeout_ms?: number;
}

/**
 * The user's active embedding endpoint. Needs `embeddings: true` in `meta.uses`. At most 16 calls
 * per run. Each text is at most 32 KiB, and the texts of a call 2 MiB together. A failed call
 * throws with `kind` `unavailable` when no endpoint is set up or it gave no answer, `refused` when
 * a space blocks the model, is paused, or has spent its budget, and `timeout` when it ran out of
 * time. Read-only tools may call it.
 */
interface AppEmbeddings {
  /**
   * `[{ index, score }]`, best first, for up to 2,048 texts. `score` is the cosine similarity
   * with `query`, from -1 to 1. It is no probability, and its scale differs per model.
   */
  rank(
    query: string,
    texts: string[],
    options?: EmbeddingOptions & { top_k?: number },
  ): Promise<{ index: number; score: number }[]>;
  /**
   * A vector of length 1 for each of up to 256 texts, in their order. `role` says what the
   * vectors serve in a search. Leave it out to compare the texts with each other. Vectors of
   * different models or widths cannot be compared, so keep `model` and `dimensions` beside
   * stored ones. `dimensions` is null when `texts` is empty.
   */
  embed(
    texts: string[],
    options?: EmbeddingOptions & { role?: "query" | "document" },
  ): Promise<{ vectors: number[][]; model: string; dimensions: number | null }>;
}

/** What an MCP tool answered. Its text and structured content are untrusted data. */
interface McpResult {
  /** The tool's text blocks, joined. */
  text: string;
  /** The tool's `structuredContent`, when it sent some and it fits. */
  structured?: any;
  /** The server flagged the result as a failure of the tool. */
  is_error: boolean;
  /** The answer was cut to 1 MiB. */
  truncated?: true;
}

/**
 * One of the user's MCP servers, as a role in `meta.uses.mcp` names it. The server runs with
 * the user's own config and sign-in; the app never sees either.
 */
interface McpServer {
  /**
   * Calls `tool`, which the role declares in `tools` and the user granted. A read-only tool may
   * call only tools the server marks read-only. At most 32 calls per run. A write that may have
   * reached the server before the call gave up ends the run with `unknown_outcome`.
   */
  call(tool: string, args?: Record<string, unknown>, options?: { timeout?: number }): Promise<McpResult>;
}

/** The second argument of every tool and trigger handler. */
interface AppContext {
  state: AppState;
  /** Secrets are added by the host and hidden in the response. */
  http(request: HttpRequest): Promise<HttpResponse>;
  /** The roles in `meta.uses.connections`, each bound to one of the user's connections. */
  connections: Record<string, Connection>;
  sessions: AppSessions;
  /**
   * Pushes `text` to the user's devices that take pushes from `caudra serve`, titled with the
   * app's name and `options.title`. Answers `queued`, or `off` when the server pushes nothing.
   * A trigger handler's only: a tool's call is refused. At most 3 per run. The text is at most
   * 1 KiB and the title one line of at most 100 bytes, neither with control, format or invisible
   * characters. Needs `notify: true` in `meta.uses`.
   */
  notify(text: string, options?: { title?: string }): Promise<{ status: "queued" | "off" }>;
  decisions: AppDecisions;
  models: AppModels;
  embeddings: AppEmbeddings;
  /** The roles in `meta.uses.mcp`, each bound to one of the user's MCP servers. */
  mcp: Record<string, McpServer>;
  log(...parts: unknown[]): void;
  /** Unix milliseconds. */
  now(): number;
}
