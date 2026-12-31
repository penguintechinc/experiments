// The gshell CLI: ps, stop, clean and daemon status. Records are rebuilt from an
// allow list, so secret prefixes and socket, proxy and policy paths never leave here.
import { posix } from 'node:path'
import { assertSandboxId, isSandboxId } from './ids.mjs'

const text = (v) => (typeof v === 'string' && v.length > 0 ? v : null)

function toRecord(raw) {
  const labels = raw.orca && typeof raw.orca === 'object' ? raw.orca : null
  return {
    id: raw.sandbox_id,
    name: text(raw.name),
    agent: text(raw.agent),
    pid: Number.isInteger(raw.pid) && raw.pid > 0 ? raw.pid : null,
    status: text(raw.status) ?? 'unknown',
    folder: text(raw.workdir) ? posix.basename(raw.workdir.replaceAll('\\', '/')) : null,
    createdAt: Number.isFinite(raw.created_at_secs) ? raw.created_at_secs : null,
    gshellVersion: text(raw.gshell_version),
    outdated: Boolean(raw.outdated),
    outdatedReason: text(raw.outdated_reason),
    features: Array.isArray(raw.features) ? raw.features.filter((f) => typeof f === 'string') : [],
    orca: labels && {
      paneKey: text(labels.pane_key),
      workspaceId: text(labels.workspace_id),
      worktreeId: text(labels.worktree_id),
      tabId: text(labels.tab_id)
    }
  }
}

export function parsePs(stdout) {
  let data
  try {
    data = JSON.parse(stdout)
  } catch {
    // V8 parse errors quote the input, so use a fixed message.
    throw new Error('gshell ps --json did not return JSON')
  }
  if (!Array.isArray(data)) throw new Error('gshell ps --json did not return a list')
  return data.filter((r) => r && isSandboxId(r.sandbox_id)).map(toRecord)
}

/** An Orca launch without a terminal pane: a native chat session. */
export const isNativeChat = (record) => Boolean(record.orca && !record.orca.paneKey)

export function createGshell({ run, bin }) {
  const call = async (args) => run(await bin(), args)
  return {
    ps: async () => parsePs(await call(['ps', '--json'])),
    stop: async (id) => void (await call(['stop', assertSandboxId(id)])),
    // --all removes every record that is not running with a live process.
    clean: async () => void (await call(['clean', '--all', '--json'])),
    daemonStop: async () => void (await call(['daemon', 'stop'])),
    daemonReload: async () => call(['daemon', 'reload']),
    async daemonStatus() {
      let out
      try {
        out = await call(['daemon', 'status'])
      } catch (error) {
        if (error.exitCode === 1) return { running: false }
        throw error
      }
      // The line also names the socket and executable; keep only pid and version.
      const pid = /\bpid=(\d+)/.exec(out)
      const version = /\bversion=([0-9A-Za-z.+-]+)/.exec(out)
      return { running: true, pid: pid ? Number(pid[1]) : null, version: version?.[1] ?? null }
    }
  }
}
