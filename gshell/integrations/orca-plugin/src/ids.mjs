// Identifiers and the gshell <-> Orca agent name mapping.

export const SANDBOX_ID = /^gs-[0-9a-f]{12}$/

export function isSandboxId(value) {
  return typeof value === 'string' && SANDBOX_ID.test(value)
}

export function assertSandboxId(value) {
  if (!isSandboxId(value)) throw new Error('invalid sandbox id')
  return value
}

// gshell and its wrappers say "agy"; Orca says "antigravity".
const ORCA_NAMES = {
  claude: ['claude'],
  codex: ['codex'],
  agy: ['antigravity'],
  opencode: ['opencode', 'opencode2']
}

/** The gshell agent name for a gshell or Orca agent name, or null when unsupported. */
export function toGshellAgent(name) {
  if (typeof name !== 'string') return null
  if (Object.hasOwn(ORCA_NAMES, name)) return name
  return Object.keys(ORCA_NAMES).find((k) => ORCA_NAMES[k].includes(name)) ?? null
}

export function wrapperName(agent, platform = process.platform) {
  const gshell = toGshellAgent(agent)
  if (!gshell) throw new Error('unsupported agent')
  return platform === 'win32' ? `gwshell-wrap-${gshell}.cmd` : `gshell-wrap-${gshell}`
}
