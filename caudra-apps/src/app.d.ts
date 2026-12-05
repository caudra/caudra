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

/** A failed host call. A tool may catch it. */
interface AppError extends Error {
  kind: "invalid_argument" | "conflict" | "timeout" | "transport" | "refused" | "unavailable";
}

/** The second argument of every tool. */
interface AppContext {
  state: AppState;
  /** Secrets are added by the host and hidden in the response. */
  http(request: HttpRequest): Promise<HttpResponse>;
  log(...parts: unknown[]): void;
  /** Unix milliseconds. */
  now(): number;
}
