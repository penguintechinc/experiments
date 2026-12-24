// Reads Orca's agentCmdOverrides (read-only), the same place scripts/setup-orca.sh writes.
// A missing override makes agent.resume start the plain, unsandboxed agent.
import { homedir } from 'node:os'
import { basename, isAbsolute, join } from 'node:path'
import { wrapperName } from './ids.mjs'

export function settingsDbPath(env = process.env, platform = process.platform) {
  const configDir =
    env.ORCA_CONFIG_DIR ||
    (platform === 'darwin'
      ? join(homedir(), 'Library', 'Application Support', 'Orca')
      : join(homedir(), '.config', 'orca'))
  return join(configDir, 'profiles', env.ORCA_PROFILE || 'local-default', 'profile-state.db')
}

export async function readOverrides(dbPath = settingsDbPath()) {
  try {
    const { DatabaseSync } = await import('node:sqlite')
    const db = new DatabaseSync(dbPath, { readOnly: true })
    try {
      const row = db
        .prepare("SELECT payload FROM profile_state_documents WHERE domain = 'settings'")
        .get()
      return JSON.parse(row.payload).agentCmdOverrides ?? {}
    } finally {
      db.close()
    }
  } catch {
    // Settings hold private values, so no parser or database detail is passed on.
    throw new Error("could not read Orca's agent command overrides")
  }
}

/** Accepts only a bare absolute path to this agent's gshell wrapper. */
export function isWrapperOverride(overrides, orcaAgent) {
  const value = overrides?.[orcaAgent]
  return (
    typeof value === 'string' &&
    isAbsolute(value) &&
    /^[A-Za-z0-9_@.+/-]+$/.test(value) &&
    basename(value) === wrapperName(orcaAgent)
  )
}

export function assertWrapperOverride(overrides, orcaAgent) {
  if (!isWrapperOverride(overrides, orcaAgent)) {
    throw new Error(
      `Orca's command for ${orcaAgent} is not ${wrapperName(orcaAgent)}, so resuming it would run unsandboxed (run make orca)`
    )
  }
}
