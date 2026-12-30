import type { OrcaWorkerApi } from 'orca/worker'
import { execFile } from 'node:child_process'
import { access, readFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import { basename, join } from 'node:path'

// Read-only probe. Never stops, starts, restarts, resumes, launches, closes or types
// into anything, and never writes a file. Each check is independent.

const TIMEOUT_MS = 5000
const SERVICE = 'penguintech-gshelld.service'
const ENV_PRESENCE = ['HOME', 'PATH', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS']
// The only process-environment values this probe ever prints.
const PROBED_ENV = ['ORCA_PANE_KEY', 'ORCA_WORKSPACE_ID', 'ORCA_WORKTREE_ID', 'ORCA_TAB_ID'] as const
const ORCA_LABELS = ['pane_key', 'workspace_id', 'worktree_id'] as const
const API_METHODS = [
  'agent.resume',
  'agent.launch',
  'agents.list',
  'workspace.list',
  'terminal.create',
  'terminal.close',
  'terminal.focus',
  'statusBar.update'
]
const WRAP_AGENTS = ['claude', 'codex', 'antigravity', 'opencode'] as const
const MAX_EVENTS = 20

type SeenEvent = {
  paneKey: string
  workspaceId: string | null
  workspaceListId?: string
  terminalId?: string
  sessionIdSet: boolean
}

type Sandbox = Record<string, unknown>

// Shared state between checks. Only the fields listed above are ever stored.
const seenEvents: SeenEvent[] = []
let eventsTotal = 0
let serviceActive = false
let sandboxes: Sandbox[] | null = null

const show = (v: unknown): string => (v === undefined || v === null ? 'null' : JSON.stringify(v))
const setOrUnset = (v: unknown): 'set' | 'unset' =>
  typeof v === 'string' && v.length > 0 ? 'set' : 'unset'

function errText(err: unknown): string {
  const msg = err instanceof Error ? err.message : String(err)
  return msg.split('\n')[0].slice(0, 300)
}

function withTimeout<T>(p: Promise<T>, label: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const expired = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${label} timed out`)), TIMEOUT_MS)
  })
  return Promise.race([p, expired]).finally(() => clearTimeout(timer))
}

// Runs a binary with an argument array (no shell). On failure only the exit code or
// signal is reported, so stderr (which could echo sensitive text) is never printed.
function run(file: string, args: string[]): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(
      file,
      args,
      { timeout: TIMEOUT_MS, maxBuffer: 4 * 1024 * 1024, shell: false, windowsHide: true },
      (err, stdout) => {
        if (err) {
          const e = err as NodeJS.ErrnoException & { signal?: string }
          reject(new Error(`exit ${e.code ?? e.signal ?? 'error'}`))
          return
        }
        resolve(String(stdout))
      }
    )
  })
}

type Check = { title: string; run: () => Promise<string[]> }

async function checkApi(orca: OrcaWorkerApi): Promise<string[]> {
  const lines = [`orca.api: ${orca.api.major}.${orca.api.minor}`]
  for (const m of API_METHODS) {
    lines.push(`host.has(${m}): ${orca.host.has(m)}`)
  }
  return lines
}

async function checkEnv(): Promise<string[]> {
  return ENV_PRESENCE.map((k) => `${k}: ${setOrUnset(process.env[k])}`)
}

async function checkService(): Promise<string[]> {
  const out = await withTimeout(
    run('systemctl', ['--user', 'show', '-p', 'LoadState,ActiveState,MainPID', SERVICE]),
    'systemctl'
  )
  const lines = out.split('\n').map((l) => l.trim()).filter((l) => l.length > 0)
  serviceActive = lines.includes('ActiveState=active')
  return lines
}

async function checkGshellPs(): Promise<string[]> {
  const gshellPath = join(homedir(), '.local', 'bin', 'gshell')
  try {
    await access(gshellPath)
  } catch {
    sandboxes = null
    return ['gshell at ~/.local/bin/gshell: missing']
  }
  // `gshell ps` does not auto-start gshelld (see crates/gshell/src/main.rs cmd_ps), so it
  // runs regardless of the service state; it only reads the control socket.
  const out = await withTimeout(run(gshellPath, ['ps', '--json']), 'gshell ps')
  let parsed: unknown
  try {
    parsed = JSON.parse(out)
  } catch {
    // Generic message: V8 parse errors can echo input text.
    throw new Error('gshell ps --json output is not JSON')
  }
  if (!Array.isArray(parsed)) throw new Error('gshell ps --json did not return an array')
  sandboxes = parsed as Sandbox[]
  const lines = [`gshell at ~/.local/bin/gshell: found; sandboxes: ${sandboxes.length}`]
  for (const sb of sandboxes) {
    lines.push(
      `sandbox_id=${show(sb.sandbox_id)} agent=${show(sb.agent)} status=${show(sb.status)} pid=${
        typeof sb.pid === 'number' ? 'set' : 'unset'
      }`
    )
    const orca = sb.orca as Record<string, unknown> | null | undefined
    if (!orca || typeof orca !== 'object') {
      lines.push('  orca: not launched by Orca')
      continue
    }
    for (const k of ORCA_LABELS) {
      if (typeof orca[k] === 'string') lines.push(`  orca.${k}=${show(orca[k])}`)
    }
  }
  return lines
}

// Reads only the probed keys from /proc/<pid>/environ. Other entries are dropped unseen.
async function readProbedEnv(pid: number): Promise<Record<string, string>> {
  const raw = await readFile(`/proc/${pid}/environ`)
  const found: Record<string, string> = {}
  for (const entry of raw.toString('utf8').split('\0')) {
    const eq = entry.indexOf('=')
    if (eq <= 0) continue
    const key = entry.slice(0, eq)
    if ((PROBED_ENV as readonly string[]).includes(key)) found[key] = entry.slice(eq + 1)
  }
  return found
}

async function parentPid(pid: number): Promise<number> {
  const stat = await readFile(`/proc/${pid}/stat`, 'utf8')
  // Fields after the last ')' are: state ppid ...; comm may itself contain spaces or ')'.
  const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ')
  return Number(fields[1])
}

async function checkSandboxEnv(): Promise<string[]> {
  if (sandboxes === null) return ['skipped: no gshell ps data']
  if (process.platform !== 'linux') return ['skipped: not Linux']
  const withPid = sandboxes.filter((sb) => Number.isInteger(sb.pid) && (sb.pid as number) > 0)
  if (withPid.length === 0) return ['no sandboxes with a pid']
  const lines: string[] = []
  for (const sb of withPid) {
    lines.push(`sandbox_id=${show(sb.sandbox_id)}`)
    let pid = sb.pid as number
    for (let level = 0; level <= 6; level++) {
      const label = level === 0 ? '  sandbox process' : `  ancestor ${level}`
      try {
        const env = await readProbedEnv(pid)
        const parts = PROBED_ENV.map((k) => `${k}=${env[k] === undefined ? 'unset' : JSON.stringify(env[k])}`)
        lines.push(`${label}: ${parts.join(' ')}`)
        const ppid = await parentPid(pid)
        if (!Number.isInteger(ppid) || ppid <= 1) break
        pid = ppid
      } catch (err) {
        lines.push(`${label}: ERROR ${errText(err)}`)
        break
      }
    }
  }
  return lines
}

async function checkAgentsAndWorkspaces(orca: OrcaWorkerApi): Promise<string[]> {
  const lines: string[] = []
  try {
    const res = (await withTimeout(orca.host.call('agents.list'), 'agents.list')) as {
      agents: { agent: string | null; state: string; terminalId: string | null; sessionId?: string | null }[]
    }
    lines.push(`agents: ${res.agents.length}`)
    for (const a of res.agents) {
      lines.push(
        `  agent=${show(a.agent)} state=${show(a.state)} terminalId=${show(a.terminalId)} sessionId=${setOrUnset(a.sessionId)}`
      )
    }
  } catch (err) {
    lines.push(`agents.list ERROR: ${errText(err)}`)
  }
  try {
    const res = (await withTimeout(orca.host.call('workspace.list'), 'workspace.list')) as {
      workspaces: { id: string; kind: string; hostId: string | null }[]
      truncated: boolean
    }
    lines.push(`workspaces: ${res.workspaces.length} truncated=${res.truncated}`)
    for (const w of res.workspaces) {
      lines.push(`  id=${show(w.id)} kind=${show(w.kind)} hostId=${show(w.hostId)}`)
    }
  } catch (err) {
    lines.push(`workspace.list ERROR: ${errText(err)}`)
  }
  return lines
}

function checkEvents(): string[] {
  const lines = [`agent.status.changed seen since worker start: ${eventsTotal} (last ${seenEvents.length} kept)`]
  for (const e of seenEvents) {
    lines.push(
      `  paneKey=${show(e.paneKey)} workspaceId=${show(e.workspaceId)} workspaceListId=${show(
        e.workspaceListId
      )} terminalId=${show(e.terminalId)} sessionId=${e.sessionIdSet ? 'set' : 'unset'}`
    )
  }
  return lines
}

async function checkSettings(): Promise<string[]> {
  // Mirrors scripts/setup-orca.sh: $ORCA_CONFIG_DIR/profiles/$ORCA_PROFILE/profile-state.db,
  // domain 'settings'. Opened read-only; nothing is created or written.
  const configDir = process.env.ORCA_CONFIG_DIR || join(homedir(), '.config', 'orca')
  const profile = process.env.ORCA_PROFILE || 'local-default'
  const dbPath = join(configDir, 'profiles', profile, 'profile-state.db')
  try {
    await access(dbPath)
  } catch {
    return ['settings database: missing']
  }
  let sqlite: { DatabaseSync: new (path: string, opts: { readOnly: boolean }) => any }
  try {
    sqlite = (await import('node:sqlite')) as typeof sqlite
  } catch {
    return ['skipped: node:sqlite unavailable in this worker runtime']
  }
  const db = new sqlite.DatabaseSync(dbPath, { readOnly: true })
  try {
    const row = db
      .prepare("SELECT payload FROM profile_state_documents WHERE domain = 'settings'")
      .get() as { payload?: string } | undefined
    let data: Record<string, unknown> = {}
    if (row?.payload) {
      try {
        data = JSON.parse(row.payload) as Record<string, unknown>
      } catch {
        // Generic message: V8 parse errors can echo settings text.
        return ['settings document: not parseable']
      }
    }
    const overrides = (data.agentCmdOverrides ?? {}) as Record<string, unknown>
    const lines = ['agentCmdOverrides:']
    for (const agent of WRAP_AGENTS) {
      const v = overrides[agent]
      if (v === undefined || v === null || v === '') {
        lines.push(`  ${agent}: unset`)
      } else {
        const wrap = typeof v === 'string' && basename(v).startsWith('gshell-wrap-')
        lines.push(`  ${agent}: set, basename starts with gshell-wrap-: ${wrap ? 'yes' : 'no'}`)
      }
    }
    return lines
  } finally {
    db.close()
  }
}

async function buildReport(orca: OrcaWorkerApi): Promise<string> {
  const checks: Check[] = [
    { title: '1. orca.api and host.has()', run: () => checkApi(orca) },
    { title: '2. Worker environment (set/unset only)', run: checkEnv },
    { title: '3. systemd user service', run: checkService },
    { title: '4. gshell ps (filtered)', run: checkGshellPs },
    { title: '5. Orca pane labels from sandbox process ancestry', run: checkSandboxEnv },
    { title: '6. Agents and workspaces', run: () => checkAgentsAndWorkspaces(orca) },
    { title: '7. Events seen', run: async () => checkEvents() },
    { title: '8. agentCmdOverrides in settings', run: checkSettings }
  ]
  const out = ['gVisor Probe report (read-only)', `generated: ${new Date().toISOString()}`]
  for (const check of checks) {
    out.push('', `== ${check.title}`)
    try {
      out.push(...(await check.run()))
    } catch (err) {
      out.push(`ERROR: ${errText(err)}`)
    }
  }
  return out.join('\n')
}

export default function activate(orca: OrcaWorkerApi): void {
  orca.events.on('agent.status.changed', (ev) => {
    eventsTotal += 1
    seenEvents.push({
      paneKey: ev.paneKey,
      workspaceId: ev.workspaceId,
      workspaceListId: ev.workspaceListId,
      terminalId: ev.terminalId,
      sessionIdSet: typeof ev.sessionId === 'string' && ev.sessionId.length > 0
    })
    if (seenEvents.length > MAX_EVENTS) seenEvents.shift()
  })

  orca.commands.register('gvisor-probe.report', async () => {
    const report = await buildReport(orca)
    orca.log(report)
    return report
  })
}
