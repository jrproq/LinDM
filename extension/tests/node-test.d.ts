declare module "node:test" {
  export interface TestContext {
    skip(message?: string): void;
  }
  export function describe(name: string, fn: () => void | Promise<void>): void;
  export function test(name: string, fn: (t: TestContext) => void | Promise<void>): void;
}

declare module "node:assert/strict" {
  const assert: {
    equal<T>(actual: unknown, expected: T, message?: string): asserts actual is T;
    deepEqual(actual: unknown, expected: unknown, message?: string): void;
    ok(value: unknown, message?: string): asserts value;
  };
  export default assert;
}

declare module "node:fs/promises" {
  export function readFile(path: string, encoding: "utf8"): Promise<string>;
  export function mkdtemp(prefix: string): Promise<string>;
  export function rm(path: string, options?: { recursive?: boolean; force?: boolean }): Promise<void>;
  export function access(path: string): Promise<void>;
}

declare module "node:path" {
  const path: {
    dirname(p: string): string;
    resolve(...paths: string[]): string;
    join(...paths: string[]): string;
  };
  export default path;
}

declare module "node:url" {
  export function fileURLToPath(url: string): string;
}

declare module "node:os" {
  export function tmpdir(): string;
}

declare module "node:child_process" {
  export interface ChildProcess {
    stdout: { on(event: "data", cb: (chunk: { toString(enc?: string): string }) => void): void } | null;
    stderr: { on(event: "data", cb: (chunk: { toString(enc?: string): string }) => void): void } | null;
    killed: boolean;
    exitCode: number | null;
    kill(signal?: string): boolean;
    on(event: "exit", cb: (code: number | null, signal: string | null) => void): void;
    on(event: "error", cb: (err: Error) => void): void;
  }
  export function spawn(
    command: string,
    args: readonly string[],
    options?: { stdio?: [string, string, string]; env?: Record<string, string | undefined> }
  ): ChildProcess;
}

declare const process: {
  platform: string;
  env: Record<string, string | undefined>;
};
