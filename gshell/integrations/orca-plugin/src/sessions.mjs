// Links a sandbox to an Orca terminal and session. It never chooses between two candidates.
import { toGshellAgent } from './ids.mjs'
import { isNativeChat } from './gshell.mjs'

export const MAX_LINKS = 200

/** Returns a copy of `links` (keyed by pane key) updated from an agent.status.changed event. */
export function learnLink(links, event) {
  if (!event || typeof event.paneKey !== 'string' || !event.paneKey) return links
  const old = links[event.paneKey] ?? {}
  const next = { ...links }
  delete next[event.paneKey]
  next[event.paneKey] = {
    terminalId: event.terminalId ?? old.terminalId ?? null,
    sessionId: event.sessionId ?? old.sessionId ?? null,
    workspaceId: event.workspaceListId ?? event.workspaceId ?? old.workspaceId ?? null
  }
  const keys = Object.keys(next)
  for (const key of keys.slice(0, Math.max(0, keys.length - MAX_LINKS))) delete next[key]
  return next
}

/** The one local workspace whose id is exactly a label of this record, or null. */
export function workspaceFor(record, workspaces) {
  const labels = [record.orca?.workspaceId, record.orca?.worktreeId].filter(Boolean)
  const found = workspaces.filter(
    (w) => labels.includes(w.id) && (w.hostId === null || w.hostId === 'local')
  )
  return found.length === 1 ? found[0] : null
}

const unlinked = (reason) => ({ linked: false, reason })

/**
 * @param records sanitized gshell records
 * @param context { links, workspaces, agentsByWorkspace: Map<workspaceId, agents> }
 * @returns Map<sandboxId, link>; native chat and non-running records are left out
 */
export function resolveSessions(records, { links, workspaces, agentsByWorkspace }) {
  const running = records.filter((r) => r.status === 'running' && !isNativeChat(r))
  const result = new Map()
  const claimed = new Set()
  const paneCounts = new Map()
  for (const r of running) {
    const key = r.orca?.paneKey
    if (key) paneCounts.set(key, (paneCounts.get(key) ?? 0) + 1)
  }
  const local = new Set(
    workspaces.filter((w) => w.hostId === null || w.hostId === 'local').map((w) => w.id)
  )
  const fallback = []

  for (const record of running) {
    const agent = toGshellAgent(record.agent)
    if (!record.orca || !agent) {
      result.set(record.id, unlinked('not linked to Orca'))
      continue
    }
    if (paneCounts.get(record.orca.paneKey) > 1) {
      result.set(record.id, unlinked('two sandboxes share one terminal pane'))
      continue
    }
    const link = Object.hasOwn(links, record.orca.paneKey) ? links[record.orca.paneKey] : null
    if (!link) {
      fallback.push({ record, agent })
      continue
    }
    const workspaceId = local.has(link.workspaceId) ? link.workspaceId : workspaceFor(record, workspaces)?.id
    const entry = (agentsByWorkspace.get(workspaceId) ?? []).find(
      (a) => link.terminalId && a.terminalId === link.terminalId
    )
    if (!workspaceId || !entry || toGshellAgent(entry.agent) !== agent) {
      result.set(record.id, unlinked('its Orca terminal no longer matches'))
      continue
    }
    claimed.add(entry.terminalId)
    result.set(record.id, {
      linked: true,
      workspaceId,
      terminalId: entry.terminalId,
      sessionId: entry.sessionId ?? link.sessionId ?? null,
      agent: entry.agent
    })
  }

  for (const { record, agent } of fallback) {
    const workspace = workspaceFor(record, workspaces)
    if (!workspace) {
      result.set(record.id, unlinked('workspace not found in Orca'))
      continue
    }
    const sandboxes = fallback.filter(
      (f) => f.agent === agent && workspaceFor(f.record, workspaces)?.id === workspace.id
    )
    const entries = (agentsByWorkspace.get(workspace.id) ?? []).filter(
      (a) => toGshellAgent(a.agent) === agent && !claimed.has(a.terminalId)
    )
    if (sandboxes.length !== 1 || entries.length !== 1 || !entries[0].terminalId) {
      result.set(record.id, unlinked('no unambiguous Orca session'))
      continue
    }
    result.set(record.id, {
      linked: true,
      workspaceId: workspace.id,
      terminalId: entries[0].terminalId,
      sessionId: entries[0].sessionId ?? null,
      agent: entries[0].agent
    })
  }
  return result
}
