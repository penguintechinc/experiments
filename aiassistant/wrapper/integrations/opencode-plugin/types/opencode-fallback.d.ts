declare module '@opencode-ai/plugin' {
  export type ZodSchema<T> = {
    optional(): ZodSchema<T | undefined>
    _type: T
  }

  export type ZodNamespace = {
    string(): ZodSchema<string>
    array<S extends ZodSchema<unknown>>(item: S): ZodSchema<Array<S['_type']>>
    enum<const T extends readonly [string, ...string[]]>(values: T): ZodSchema<T[number]>
    number(): {
      int(): {
        min(n: number): {
          max(m: number): ZodSchema<number>
        }
      }
    }
  }

  export type ZodRawShape = Record<string, ZodSchema<unknown>>
  export type InferShape<A extends ZodRawShape> = { [K in keyof A]: A[K]['_type'] }

  export type ToolContext = {
    sessionID: string
    messageID: string
    agent: string
    directory: string
    worktree: string
    abort: AbortSignal
  }

  export type ToolDefinition = {
    description: string
    args: ZodRawShape
    execute(args: Record<string, unknown>, context: ToolContext): Promise<string>
  }

  export const tool: {
    <A extends ZodRawShape>(input: {
      description: string
      args: A
      execute(args: InferShape<A>, context: ToolContext): Promise<string>
    }): ToolDefinition
    schema: ZodNamespace
  }

  export type Event =
    | { type: 'session.created'; properties: { info: { id: string; directory: string } } }
    | { type: 'session.idle'; properties: { sessionID: string } }
    | { type: 'session.compacted'; properties: { sessionID: string } }

  export type Part =
    | { type: 'text'; text: string }
    | { type: string; text?: string }

  export type PluginInput = {
    client: {
      app: {
        log(opts: {
          body: {
            service: string
            level: 'debug' | 'info' | 'warn' | 'error'
            message: string
          }
        }): Promise<unknown>
      }
      tui: {
        showToast(opts: {
          body: {
            title?: string
            message: string
            variant: 'info' | 'success' | 'warning' | 'error'
            duration?: number
          }
        }): Promise<unknown>
      }
    }
    directory: string
    worktree: string
  }

  export type Hooks = {
    event?: (input: { event: Event }) => Promise<void>
    'chat.message'?: (
      input: { sessionID: string },
      output: { parts: Part[] },
    ) => Promise<void>
    'experimental.chat.system.transform'?: (
      input: { sessionID?: string },
      output: { system: string[] },
    ) => Promise<void>
    'experimental.session.compacting'?: (
      input: { sessionID: string },
      output: { context: string[]; prompt?: string },
    ) => Promise<void>
    'tool.execute.before'?: (
      input: { tool: string; sessionID: string; callID: string },
      output: { args: unknown },
    ) => Promise<void>
    'tool.execute.after'?: (
      input: { tool: string; sessionID: string; callID: string; args: unknown },
      output: { title: string; output: string; metadata: unknown },
    ) => Promise<void>
    tool?: Record<string, ToolDefinition>
  }

  export type Plugin = (input: PluginInput, options?: Record<string, unknown>) => Promise<Hooks>
  export type PluginModule = { id?: string; server: Plugin; tui?: never }
}
