declare function help(topic?: string | null): Promise<string>;
declare function store(key: string, value: unknown): void;
declare function load<T = any>(key: string): T | undefined;
declare function withTimeout<T>(seconds: number, start: () => Promise<T>): Promise<T>;
declare const console: { log(...values: unknown[]): void; warn(...values: unknown[]): void };
interface HostError extends Error { code?: string; suggestions?: readonly string[] }
interface Issue { id: number; title: string; open: boolean }
declare const agents: {
  commission(target: string, text: string): Promise<{ target: string; outcome: string }>;
};
declare const clock: { now(): Promise<number> };
declare const files: {
  read(path: string): Promise<string>;
  write(path: string, text: string): Promise<{ path: string; bytes: number }>;
};
declare const issues: {
  get(id: number): Promise<Issue>;
  comment(id: number, text: string): Promise<{ issue: number; chars: number }>;
};
declare const jobs: { status(name: string, attempt: number): Promise<{ done: boolean }> };
declare const net: { fetch(url: string): Promise<{ url: string; status: number }> };
