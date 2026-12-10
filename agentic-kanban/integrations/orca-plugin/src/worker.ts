import type { OrcaWorkerApi } from 'orca/worker'
import { spawn } from 'node:child_process'

const DEFAULT_URL = 'http://127.0.0.1:3847'

function resolveBaseUrl(settingsUrl?: unknown): string {
  if (typeof settingsUrl === 'string' && settingsUrl.trim().length > 0) {
    return settingsUrl.trim().replace(/\/+$/, '')
  }
  const envUrl = process.env.AGENTIC_KANBAN_URL
  if (typeof envUrl === 'string' && envUrl.trim().length > 0) {
    return envUrl.trim().replace(/\/+$/, '')
  }
  return DEFAULT_URL
}

async function isServerRunning(baseUrl: string): Promise<boolean> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), 1500)
  try {
    const res = await fetch(`${baseUrl}/`, {
      method: 'GET',
      signal: controller.signal
    })
    return res.ok || res.status < 500
  } catch {
    return false
  } finally {
    clearTimeout(timer)
  }
}

async function startKanbanServer(
  orca: OrcaWorkerApi,
  baseUrl: string
): Promise<{ started: boolean; running: boolean; method: string; message: string }> {
  if (await isServerRunning(baseUrl)) {
    return {
      started: false,
      running: true,
      method: 'existing',
      message: `Agentic Kanban is already running at ${baseUrl}`
    }
  }

  let method = 'spawn'
  try {
    if (
      orca.host.has('workspace.readContext') &&
      orca.host.has('terminal.create')
    ) {
      const ctx = await orca.host.call('workspace.readContext', {})
      if (ctx?.workspaceId) {
        await orca.host.call('terminal.create', {
          workspaceId: ctx.workspaceId,
          title: 'Agentic Kanban Server',
          command: 'agentic-kanban serve'
        })
        method = 'terminal'
      }
    }
  } catch (err) {
    orca.log(`terminal.create unavailable, falling back to detached spawn: ${String(err)}`)
  }

  if (method === 'spawn') {
    const child = spawn('agentic-kanban', ['serve'], {
      detached: true,
      stdio: 'ignore',
      env: process.env
    })
    child.unref()
  }

  // Poll briefly for server readiness
  for (let i = 0; i < 12; i++) {
    await new Promise((r) => setTimeout(r, 500))
    if (await isServerRunning(baseUrl)) {
      return {
        started: true,
        running: true,
        method,
        message: `Started agentic-kanban serve (${method}) at ${baseUrl}`
      }
    }
  }

  return {
    started: true,
    running: false,
    method,
    message: `Launched agentic-kanban serve (${method}), still waiting for ${baseUrl}`
  }
}

export default function activate(orca: OrcaWorkerApi): void {
  const getUrl = async (): Promise<string> => {
    try {
      const all = await orca.settings.getAll()
      return resolveBaseUrl(all?.url)
    } catch {
      return resolveBaseUrl()
    }
  }

  orca.panels.handle('getConfig', async () => {
    const url = await getUrl()
    const running = await isServerRunning(url)
    return { url, running }
  })

  orca.panels.handle('startServer', async () => {
    const url = await getUrl()
    const result = await startKanbanServer(orca, url)
    return { url, ...result }
  })

  orca.commands.register('agentic-kanban.start-server', async () => {
    const url = await getUrl()
    const result = await startKanbanServer(orca, url)
    orca.log(result.message)
    return result.message
  })

  orca.commands.register('agentic-kanban.status', async () => {
    const url = await getUrl()
    const running = await isServerRunning(url)
    return running
      ? `Agentic Kanban is running at ${url}`
      : `Agentic Kanban is not reachable at ${url}`
  })

  orca.log('Agentic Kanban plugin activated')
}
