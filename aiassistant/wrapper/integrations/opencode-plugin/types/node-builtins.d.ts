declare module 'node:process' {
  const processShim: {
    env: Record<string, string | undefined>
    getuid?: () => number
  }
  export default processShim
}

declare module 'node:buffer' {
  export class Buffer {
    readonly byteLength: number
    static from(value: string, encoding?: string): Buffer
    static concat(chunks: readonly Buffer[]): Buffer
    toString(encoding?: string): string
  }
}

declare module 'node:timers' {
  export type TimerHandle = { unref?: () => void }
  export function setTimeout(fn: () => void, ms: number): TimerHandle
  export function clearTimeout(handle: TimerHandle): void
  export function setInterval(fn: () => void, ms: number): TimerHandle
  export function clearInterval(handle: TimerHandle): void
}

declare module 'node:os' {
  export function tmpdir(): string
}

declare module 'node:path' {
  export function isAbsolute(p: string): boolean
  export function join(...parts: string[]): string
  export function resolve(...parts: string[]): string
}

declare module 'node:crypto' {
  export function createHash(algorithm: string): {
    update(data: string | Uint8Array): { digest(encoding: 'hex' | 'base64'): string }
  }
}

declare module 'node:http' {
  import type { Buffer } from 'node:buffer'

  export type IncomingMessage = {
    statusCode?: number
    on(event: 'data', cb: (chunk: Buffer) => void): void
    on(event: 'end', cb: () => void): void
  }

  export type ClientRequest = {
    setTimeout(ms: number, cb: () => void): void
    on(event: 'error', cb: (err: Error & { code?: string }) => void): void
    write(chunk: string | Buffer): void
    end(): void
    destroy(err?: Error): void
  }

  export function request(
    options: {
      socketPath?: string
      path?: string
      method?: string
      headers?: Record<string, string>
    },
    cb: (res: IncomingMessage) => void,
  ): ClientRequest

  const httpDefault: { request: typeof request }
  export default httpDefault
}

declare module 'node:child_process' {
  import type { Buffer } from 'node:buffer'

  export type ChildProcess = {
    stdin: { write(chunk: string): void; end(): void }
    stdout: { on(event: 'data', cb: (chunk: Buffer) => void): void }
    stderr: { on(event: 'data', cb: (chunk: Buffer) => void): void }
    on(event: 'error', cb: (err: Error & { code?: string }) => void): void
    on(event: 'close', cb: (code: number | null) => void): void
    kill(signal?: string): void
    unref(): void
  }

  export function spawn(
    command: string,
    args: readonly string[],
    options?: {
      detached?: boolean
      stdio?: unknown
      env?: Record<string, string | undefined>
    },
  ): ChildProcess
}
