declare module 'node:process' {
  const processShim: {
    env: Record<string, string | undefined>
    platform?: string
    getuid?: () => number
  }
  export default processShim
}

declare module 'node:buffer' {
  export class Buffer {
    readonly length: number
    readonly byteLength: number
    [index: number]: number
    static alloc(size: number): Buffer
    static allocUnsafe(size: number): Buffer
    static from(value: string | Uint8Array | readonly number[], encoding?: string): Buffer
    static concat(chunks: readonly Buffer[]): Buffer
    readUInt16BE(offset?: number): number
    writeUInt16BE(value: number, offset?: number): number
    writeUInt32BE(value: number, offset?: number): number
    subarray(start?: number, end?: number): Buffer
    toString(encoding?: string, start?: number, end?: number): string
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
  export function homedir(): string
  export function tmpdir(): string
}

declare module 'node:path' {
  export function basename(path: string, suffix?: string): string
  export function dirname(path: string): string
  export function isAbsolute(path: string): boolean
  export function join(...parts: string[]): string
  export function resolve(...parts: string[]): string
}

declare module 'node:fs' {
  export function existsSync(path: string): boolean
  export function statSync(path: string): { isDirectory(): boolean; isFile(): boolean }
  export function readFileSync(path: string, encoding: 'utf8'): string
  export function readFileSync(path: string): import('node:buffer').Buffer
}

declare module 'node:crypto' {
  export function randomBytes(size: number): import('node:buffer').Buffer
  export function createHash(algorithm: string): {
    update(data: string | Uint8Array): { digest(encoding: 'hex' | 'base64'): string }
  }
}

declare module 'node:url' {
  export class URL {
    protocol: string
    hostname: string
    port: string
    pathname: string
    search: string
    constructor(input: string, base?: string)
  }
}

declare module 'node:tls' {
  import type { Buffer } from 'node:buffer'

  export type TLSSocket = {
    authorized: boolean
    authorizationError?: Error
    setTimeout(ms: number, cb?: () => void): void
    on(event: 'secureConnect', cb: () => void): void
    on(event: 'data', cb: (chunk: Buffer) => void): void
    on(event: 'error', cb: (err: Error & { code?: string }) => void): void
    on(event: 'timeout', cb: () => void): void
    on(event: 'close', cb: (hadError: boolean) => void): void
    removeAllListeners(): void
    write(chunk: string | Buffer): boolean
    end(chunk?: string | Buffer): void
    destroy(err?: Error): void
  }

  export function connect(options: {
    host: string
    port: number
    ca?: Buffer
    servername?: string
    minVersion?: string
    rejectUnauthorized?: boolean
  }): TLSSocket

  const tlsDefault: { connect: typeof connect }
  export default tlsDefault
}

declare module 'node:child_process' {
  import type { Buffer } from 'node:buffer'

  export type ChildProcess = {
    stdin?: { write(chunk: string): void; end(): void }
    stdout?: { on(event: 'data', cb: (chunk: Buffer) => void): void }
    stderr?: { on(event: 'data', cb: (chunk: Buffer) => void): void }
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
