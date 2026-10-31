/** A phase the run moves through, shown in the progress display. */
interface WorkflowPhase {
  title: string;
  detail?: string;
}

/** The header every workflow starts with: `export const meta = { ... };`. */
interface WorkflowMeta {
  /** Kebab-case, at most 64 bytes; the file is named `<name>.ts` or `<name>.js`. */
  name: string;
  description: string;
  when_to_use?: string;
  phases?: WorkflowPhase[];
}

/** The launch arguments: an object, or `null` when the launcher passed none. */
declare const args: any;

type CapabilityMode = {{CAPABILITY_MODES}};
type ModelJob = {{MODEL_JOBS}};

interface AgentOptions {
  /** Shown in the roster and the run log. Default `agent-<n>`. */
  label?: string;
  /** `"read-only"` (default) runs a plan task; the others run a build task. */
  capability_mode?: CapabilityMode;
  /** A JSON Schema object; `output` is then the validated object. */
  output_schema?: Record<string, any>;
  phase?: string;
  profile?: string;
  /** A model job, never a model id. Omit it to use the session's subagent model. */
  model_job?: ModelJob;
}

interface AgentResult<T = any> {
  agent_id: string;
  success: boolean;
  /** The final text, or the validated object when `output_schema` was given, or `null` on failure. */
  output: T;
  cancelled: boolean;
  tokens_used: number;
  duration_ms: number;
}

/** Runs one subagent. A host failure rejects; an agent that ran and failed resolves with `success: false`. */
declare function agent<T = any>(prompt: string, options?: AgentOptions): Promise<AgentResult<T>>;

type DecisionContent = string | Record<string, any> | any[];

type DecisionQuestion =
  | { type: "predicate"; name: string; instructions: DecisionContent }
  | {
      type: "choice";
      name: string;
      instructions: DecisionContent;
      choices: (string | { value: string; description?: DecisionContent })[];
    }
  | {
      type: "score";
      name: string;
      instructions: DecisionContent;
      levels: (string | { label: string; description?: DecisionContent })[];
    };

interface DecisionOptions {
  /** A decision model, not an agent model. */
  model?: string;
  timeout_ms?: number;
}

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

interface Decision {
  model: string;
  answers: DecisionAnswer[];
  by_name: Record<string, any>;
}

/** Asks the user's decision endpoint the questions about `input`. */
declare function decide(input: any, questions: DecisionQuestion[], options?: DecisionOptions): Promise<Decision>;

interface RerankOptions extends DecisionOptions {
  /** 0 to 1; drops lower scores. */
  threshold?: number;
  /** Keeps at most this many. */
  top_k?: number;
}

/** Orders `candidates` by relevance to `query`, best first; `index` points into `candidates`. */
declare function rerank(
  query: string,
  candidates: (string | Record<string, any>)[],
  options?: RerankOptions,
): Promise<{ index: number; score: number }[]>;

/** Writes an artifact under the state directory and resolves with its absolute path. */
declare function write_scratch_file(name: string, content: string): Promise<string>;

/** Moves the progress display to `title`. */
declare function phase(title: string): void;

/** Appends a line to the run log: strings joined with spaces, other values as JSON. */
declare function log(...parts: any[]): void;

/** What the script has spent of its agent budget. `issued` counts every `agent()` call. */
declare function budget(): { issued: number; limit: number; remaining: number };

/** Ends this attempt and leaves the run paused with `message`. It cannot be caught. */
declare function pause(kind: string, message: string): never;
