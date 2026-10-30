declare namespace history {
  interface SearchOptions {
    scope?: "session" | "project" | "all";
    limit?: number;
    before?: string;
    after?: string;
    roles?: string[];
  }
  interface Match {
    id: string;
    session: string;
    text: string;
    score: number;
    timestamp: string;
  }
  interface ReadOptions {
    offset?: number;
    limit?: number;
    includeTools?: boolean;
  }
  interface Session {
    id: string;
    title: string;
    project: string;
    createdAt: string;
    updatedAt: string;
  }
  interface Page {
    matches: Match[];
    next?: string;
    total: number;
  }
  function search(query: string, options?: SearchOptions): Promise<Page>;
  function read(id: string, options?: ReadOptions): Promise<Match[]>;
  function sessions(options?: SearchOptions): Promise<Session[]>;
}

declare namespace mcp {
  interface SearchOptions {
    server?: string;
    limit?: number;
    includeSchemas?: boolean;
  }
  interface Tool {
    name: string;
    server: string;
    description: string;
    inputSchema: Record<string, unknown>;
    readOnly: boolean;
  }
  interface Server {
    name: string;
    connected: boolean;
    toolCount: number;
    transport: "stdio" | "http";
  }
  interface Resource {
    uri: string;
    name: string;
    description?: string;
    mimeType?: string;
  }
  interface CallOptions {
    timeoutMs?: number;
    idempotencyKey?: string;
    approval?: "ask" | "deny";
  }
  interface Result {
    content: string;
    isError: boolean;
  }
  function search(query: string, options?: SearchOptions): Promise<Tool[]>;
  function servers(): Promise<Server[]>;
  function resources(server: string): Promise<Resource[]>;
  function readResource(server: string, uri: string): Promise<string>;
  function call(server: string, name: string, arguments_: Record<string, unknown>, options?: CallOptions): Promise<Result>;
}

declare namespace workflow {
  interface StartOptions {
    arguments?: Record<string, unknown>;
    goal?: string;
    budget?: number;
    model?: string;
    concurrency?: number;
  }
  interface Definition {
    id: string;
    description: string;
    arguments: Record<string, unknown>;
    source: "builtin" | "project" | "user";
  }
  interface Run {
    id: string;
    workflow: string;
    state: "queued" | "running" | "completed" | "failed";
    phase: string;
    startedAt: string;
    completedAt?: string;
    result?: unknown;
  }
  interface ListOptions {
    state?: Run["state"];
    limit?: number;
    cursor?: string;
  }
  interface Event {
    sequence: number;
    phase: string;
    message: string;
    timestamp: string;
  }
  function list(): Promise<Definition[]>;
  function start(name: string, options?: StartOptions): Promise<Run>;
  function status(id: string): Promise<Run>;
  function cancel(id: string, reason?: string): Promise<void>;
  function history(id: string, options?: ListOptions): Promise<Event[]>;
}

declare namespace automation {
  interface Definition {
    id: string;
    name: string;
    armed: boolean;
    triggers: string[];
    source: "builtin" | "project" | "user";
  }
  interface ArmOptions {
    arguments?: Record<string, unknown>;
    once?: boolean;
    expiresAt?: string;
  }
  interface Validation {
    valid: boolean;
    errors: Diagnostic[];
    warnings: Diagnostic[];
  }
  interface Diagnostic {
    message: string;
    line: number;
    column: number;
    code: string;
  }
  interface Firing {
    id: string;
    automationId: string;
    startedAt: string;
    status: "completed" | "failed" | "skipped";
    actions: number;
    reason?: string;
  }
  interface HistoryOptions {
    limit?: number;
    before?: string;
  }
  function list(): Promise<Definition[]>;
  function validate(source: string): Promise<Validation>;
  function arm(id: string, options?: ArmOptions): Promise<Definition>;
  function disarm(id: string): Promise<void>;
  function history(id: string, options?: HistoryOptions): Promise<Firing[]>;
}

declare namespace image {
  interface GenerateOptions {
    prompt: string;
    size?: "1024x1024" | "1536x1024" | "1024x1536";
    quality?: "low" | "medium" | "high";
    count?: number;
    output?: string;
    references?: Reference[];
  }
  interface Reference {
    path: string;
    role?: "style" | "content";
    weight?: number;
  }
  interface Generated {
    path: string;
    width: number;
    height: number;
    mimeType: string;
    revisedPrompt?: string;
  }
  interface EditOptions {
    prompt: string;
    source: string;
    mask?: string;
    output?: string;
  }
  interface Result {
    images: Generated[];
    requestId: string;
    model: string;
  }
  interface Capabilities {
    sizes: string[];
    supportsEdit: boolean;
    supportsTransparency: boolean;
  }
  function generate(options: GenerateOptions): Promise<Result>;
  function edit(options: EditOptions): Promise<Result>;
  function capabilities(): Promise<Capabilities>;
}

declare namespace host {
  interface Environment {
    os: string;
    architecture: string;
    workingDirectory: string;
    sandboxed: boolean;
    runtimes: Runtime[];
    commands: Command[];
  }
  interface Runtime {
    name: string;
    version: string;
    path: string;
  }
  interface Command {
    name: string;
    path: string;
    version?: string;
  }
  interface EnvironmentOptions {
    commands?: string[];
    includeVersions?: boolean;
  }
  interface Limits {
    memoryBytes: number;
    fuel: number;
    wallClockMs: number;
    maxHostCalls: number;
  }
  interface Session {
    id: string;
    project: string;
    branch?: string;
    deterministic: boolean;
  }
  function environment(options?: EnvironmentOptions): Promise<Environment>;
  function limits(): Promise<Limits>;
  function session(): Promise<Session>;
}

declare namespace decisions {
  interface Question {
    name: string;
    type: "predicate" | "choice" | "score";
    instructions: string;
    choices?: string[];
    levels?: string[];
  }
  interface DecideOptions {
    timeoutMs?: number;
    model?: string;
  }
  interface Answer {
    value: string | number | boolean;
    probability: number;
  }
  interface Decision {
    byName: Record<string, Answer>;
    model: string;
  }
  interface Candidate {
    index: number;
    score: number;
  }
  interface RerankOptions {
    threshold?: number;
    topK?: number;
    timeoutMs?: number;
  }
  interface BatchOptions {
    concurrency?: number;
    failFast?: boolean;
  }
  function decide(input: unknown, questions: Question[], options?: DecideOptions): Promise<Decision>;
  function rerank(query: string, candidates: unknown[], options?: RerankOptions): Promise<Candidate[]>;
  function batch(inputs: unknown[], questions: Question[], options?: BatchOptions): Promise<Decision[]>;
}
declare function store(key: string, value: unknown): void;
declare function load<T = unknown>(key: string): T | undefined;
declare function help(name?: string): string;
