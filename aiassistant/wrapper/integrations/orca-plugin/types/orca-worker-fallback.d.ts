declare module 'orca/worker' {
  export type JsonValue =
    | string
    | number
    | boolean
    | null
    | JsonValue[]
    | { [key: string]: JsonValue }

  export type Disposable = { dispose(): void }
  export type HookContinue = { readonly __hookContinue: true }

  export type PluginHooks = {
    'agent.prompt.before': {
      event: {
        agent: string | null
        terminalId: string
        prompt: string
        inputKind: 'driving' | 'orchestration' | 'launch'
      }
      result: { deny: string }
    }
    'agent.tool.before': {
      event: {
        agent: string
        workspaceId: string | null
        terminalId?: string
        tool: string
        input: JsonValue
        callId?: string
      }
      result: { deny: string }
    }
    'agent.tool.after': {
      event: {
        agent: string
        workspaceId: string | null
        terminalId?: string
        tool: string
        input: JsonValue
        callId?: string
        output?: JsonValue
      }
      result: never
    }
  }

  export type PluginHookName = keyof PluginHooks

  export type OrcaWorkerApi = {
    readonly commands: {
      register(
        commandId: string,
        handler: (args: unknown, context: { signal: AbortSignal }) => unknown,
      ): Disposable
    }
    readonly hooks: {
      on<H extends PluginHookName>(
        hook: H,
        handler: (
          event: PluginHooks[H]['event'],
          next: (event?: PluginHooks[H]['event']) => HookContinue,
        ) =>
          | HookContinue
          | PluginHooks[H]['result']
          | void
          | Promise<HookContinue | PluginHooks[H]['result'] | void>,
      ): Disposable
    }
    readonly host: {
      has(method: string): boolean
      call(
        method: 'workspace.readContext',
        params?: Record<string, never>,
      ): Promise<{
        id?: string
        workspaceId?: string
        projectId?: string
        path?: string
        worktreePath?: string
        workspacePath?: string
        repoPath?: string
        projectPath?: string
        repoName?: string
        projectName?: string
        branch?: string
        displayName?: string
        terminals: { id: string; title?: string }[]
      } | null>
      call(
        method: 'workspace.list',
        params?: Record<string, unknown>,
      ): Promise<unknown>
      call(
        method: 'project.list',
        params?: Record<string, unknown>,
      ): Promise<unknown>
      call(
        method: 'terminal.create',
        params: { workspaceId: string; title?: string; command?: string },
      ): Promise<{ terminalId: string }>
      call(
        method: 'statusBar.update',
        params: {
          id: string
          text?: string
          icon?: string
          tone?: 'neutral' | 'accent' | 'success' | 'warning' | 'danger'
          tooltip?: string
          visible?: boolean
        },
      ): Promise<{ ok: true }>
    }
    readonly panels: {
      handle(
        name: string,
        handler: (input: JsonValue | undefined, context: unknown) => unknown,
      ): Disposable
      post(event: string, payload?: JsonValue): void
    }
    readonly events?: {
      on(event: string, handler: (payload: unknown) => void): Disposable
    }
    readonly settings: {
      get(): Promise<Record<string, JsonValue>>
    }
    log(message: string): void
  }
}
