declare module 'claude-code' {
  export interface PluginState {}

  export type Shaped<T> = T
  export type Atom<T> = { readonly key: string; readonly initial: T }
  export type Register = (on: On, options?: Record<string, unknown>) => unknown

  export type Space = number | 'xs' | 'sm' | 'md' | 'lg' | 'xl'

  export type BoxProps = {
    key?: string
    flexDirection?: 'row' | 'column' | 'row-reverse' | 'column-reverse'
    flexGrow?: number
    flexShrink?: number
    flexWrap?: 'nowrap' | 'wrap' | 'wrap-reverse'
    alignItems?: 'flex-start' | 'center' | 'flex-end' | 'stretch'
    justifyContent?: 'flex-start' | 'center' | 'flex-end' | 'space-between' | 'space-around' | 'space-evenly'
    gap?: Space
    columnGap?: Space
    rowGap?: Space
    width?: number | string
    minWidth?: number | string
    margin?: Space
    marginX?: Space
    marginY?: Space
    marginTop?: Space
    marginBottom?: Space
    padding?: Space
    paddingX?: Space
    paddingY?: Space
    borderStyle?: string
    borderColor?: string
    borderDimColor?: boolean
    children?: unknown
  }

  export type TextProps = {
    bold?: boolean
    dimColor?: boolean
    italic?: boolean
    underline?: boolean
    color?: string
    wrap?: 'wrap' | 'end' | 'middle' | 'truncate' | 'truncate-start' | 'truncate-middle' | 'truncate-end' | 'clip'
    maxLines?: number
    children?: unknown
  }

  export type ToolCallInput = {
    readonly tool: string
    readonly tool_use_id: string
    readonly [argument: string]: unknown
  }

  export type ToolCallResult =
    | {
        readonly deny: string
        readonly result?: undefined
        readonly context?: undefined
      }
    | {
        readonly result: unknown
        readonly context?: readonly string[]
        readonly deny?: undefined
      }

  export type PromptOrigin = {
    readonly kind: string
  }

  export type PromptSubmitInput = {
    readonly text: string
    readonly wait: boolean
    readonly origin: PromptOrigin
    readonly turnId?: string
    readonly isMeta?: true
    readonly context?: readonly string[]
  }

  export type PromptSubmitResult =
    | {
        readonly text: string
        readonly context?: readonly string[]
        readonly origin?: PromptOrigin
        readonly drop?: undefined
      }
    | {
        readonly drop: string
        readonly text?: undefined
        readonly context?: undefined
        readonly origin?: undefined
      }

  export type AgentReportInput = {
    readonly agentId: string
    readonly parentAgentId?: string
    readonly copiedTo?: readonly string[]
    readonly subagentType: string
    readonly status: 'completed' | 'failed' | 'stopped'
    readonly text: string
  }

  export type AgentReportResult =
    | {
        readonly text: string
        readonly warning?: string
        readonly consumed?: undefined
      }
    | {
        readonly consumed: string
        readonly text?: undefined
        readonly warning?: undefined
      }

  export type EngineInterface = {
    env: {
      get: (name: string) => Promise<string | undefined>
      set: (name: string, value: string | undefined) => Promise<Record<string, unknown>>
    }
    http: {
      fetch: (
        url: string,
        init?: {
          method?: string
          headers?: Record<string, string>
          body?: string
          socketPath?: string
          timeoutMs?: number
          redirect?: 'follow' | 'manual'
        },
      ) => Promise<{
        status: number
        ok: boolean
        headers: Record<string, string>
        text: string
      }>
    }
    clock: {
      now: () => Promise<number>
      sleep: (ms: number, options?: { signal?: AbortSignal }) => Promise<void>
      after: (ms: number, fn: () => unknown) => { cancel: () => void }
      every: (ms: number, fn: () => unknown) => { cancel: () => void }
    }
    command: {
      register: (cmd: { name: string; description: string }) => Promise<void>
    }
    ui: {
      open: (pane: { id: string; title: string }) => Promise<{ isPlaced: boolean; reason?: string }>
      resolve: (e: { component: string; requestId: string; viewport?: { rows?: number; columns?: number } }) => {
        Box: (props: BoxProps) => unknown
        Text: (props: TextProps) => unknown
      }
    }
  }

  export type On = {
    (
      pattern: 'session.start',
      hook: ($: EngineInterface, e: unknown, next: (e: unknown) => Promise<unknown>) => unknown,
    ): unknown
    (
      pattern: 'command.run',
      matcher: { command: string },
      hook: ($: EngineInterface, e: unknown) => Promise<{ text: string }>,
    ): unknown
    (
      pattern: 'tool.call',
      hook: (
        $: EngineInterface,
        e: ToolCallInput,
        next: (e: ToolCallInput) => Promise<ToolCallResult>,
      ) => ToolCallResult | Promise<ToolCallResult>,
    ): unknown
    (
      pattern: 'tool.call',
      matcher: { tool: RegExp | string },
      hook: (
        $: EngineInterface,
        e: ToolCallInput,
        next: (e: ToolCallInput) => Promise<ToolCallResult>,
      ) => ToolCallResult | Promise<ToolCallResult>,
    ): unknown
    (
      pattern: 'prompt.submit',
      hook: (
        $: EngineInterface,
        e: PromptSubmitInput,
        next: (e: PromptSubmitInput) => Promise<PromptSubmitResult>,
      ) => PromptSubmitResult | Promise<PromptSubmitResult>,
    ): unknown
    (
      pattern: 'prompt.submit',
      matcher: { origin?: { kind?: string } },
      hook: (
        $: EngineInterface,
        e: PromptSubmitInput,
        next: (e: PromptSubmitInput) => Promise<PromptSubmitResult>,
      ) => PromptSubmitResult | Promise<PromptSubmitResult>,
    ): unknown
    (
      pattern: 'agent.report',
      hook: (
        $: EngineInterface,
        e: AgentReportInput,
        next: (e: AgentReportInput) => Promise<AgentReportResult>,
      ) => AgentReportResult | Promise<AgentReportResult>,
    ): unknown
    (
      pattern: 'agent.report',
      matcher: { subagentType?: RegExp | string; status?: 'completed' | 'failed' | 'stopped' },
      hook: (
        $: EngineInterface,
        e: AgentReportInput,
        next: (e: AgentReportInput) => Promise<AgentReportResult>,
      ) => AgentReportResult | Promise<AgentReportResult>,
    ): unknown
    (
      pattern: 'ui.render',
      matcher: { component: 'Pane'; requestId: string },
      hook: (
        $: EngineInterface,
        e: { component: string; requestId: string; viewport?: { rows?: number; columns?: number } },
      ) => Promise<unknown>,
    ): unknown
  }

  export function atom<T>(
    id: { readonly plugin: string; readonly key: string },
    initial: T,
    options?: { shape: string },
  ): Atom<T>

  export function read<T>($: EngineInterface, target: Atom<T>): Promise<T>

  export function update<T>(
    $: EngineInterface,
    target: Atom<T>,
    updater: (prev: T) => T,
  ): Promise<T>
}

declare global {
  const h: (tag: unknown, props: Record<string, unknown> | null | undefined, ...children: unknown[]) => unknown
  const Fragment: (props: { children?: unknown }) => unknown
  namespace JSX {
    type Element = unknown
    interface IntrinsicElements {}
    interface ElementChildrenAttribute {
      children: unknown
    }
  }
}

export {}
