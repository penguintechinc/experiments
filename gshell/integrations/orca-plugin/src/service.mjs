// Cross-platform gshelld service control:
// - Linux:   systemd --user unit penguintech-gshelld.service
// - macOS:   launchd LaunchAgent io.penguintech.gshelld
// - Windows: gwshell.exe service <show|start|stop|restart> (forwards into WSL2 systemd --user)
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { posix } from 'node:path'

export const UNIT = 'penguintech-gshelld.service'
export const LAUNCHD_LABEL = 'io.penguintech.gshelld'

export function launchdPlistPath(home = homedir(), env = process.env) {
  const dir = env.GSHELL_LAUNCHD_DIR || posix.join(home, 'Library', 'LaunchAgents')
  return posix.join(dir, `${LAUNCHD_LABEL}.plist`)
}

function parseSystemdShow(out) {
  const fields = Object.fromEntries(
    out.split('\n').filter((l) => l.includes('=')).map((l) => l.trim().split('=', 2))
  )
  const pid = Number(fields.MainPID)
  return {
    supported: true,
    installed: fields.LoadState === 'loaded',
    active: fields.ActiveState === 'active',
    pid: pid > 0 ? pid : null
  }
}

export function createService({
  run,
  gshell,
  sleep,
  bin,
  home = homedir(),
  env = process.env,
  fileExists = existsSync,
  platform = process.platform,
  attempts = 20
}) {
  const supported = platform === 'linux' || platform === 'darwin' || platform === 'win32'
  const plistPath = launchdPlistPath(home, env)
  const systemctl = (...args) => run('systemctl', ['--user', ...args], { timeout: 60_000 })
  const launchctl = (...args) => run('launchctl', args, { timeout: 60_000 })
  const winService = async (verb) => run(await bin(), ['service', verb], { timeout: 60_000 })
  const label = platform === 'darwin' ? LAUNCHD_LABEL : UNIT

  async function show() {
    if (!supported) return { supported: false, installed: false, active: false, pid: null }
    if (platform === 'linux') {
      return parseSystemdShow(await systemctl('show', '-p', 'LoadState,ActiveState,MainPID', UNIT))
    }
    if (platform === 'win32') {
      return parseSystemdShow(await winService('show'))
    }
    const installed = Boolean(fileExists(plistPath))
    let pid = null
    try {
      const out = await launchctl('list', LAUNCHD_LABEL)
      const match = /"PID"\s*=\s*(\d+)/.exec(out)
      if (match) {
        const parsed = Number(match[1])
        pid = parsed > 0 ? parsed : null
      }
    } catch {
      // Not currently loaded in launchd.
    }
    return { supported: true, installed, active: pid !== null, pid }
  }

  async function status() {
    const unit = await show()
    let version = null
    if (unit.active) version = (await gshell.daemonStatus().catch(() => null))?.version ?? null
    return { ...unit, version }
  }

  /** The daemon answering on the socket must be the service manager's main process. */
  async function healthCheck() {
    for (let i = 0; i < attempts; i++) {
      const unit = await show()
      const daemon = await gshell.daemonStatus().catch(() => ({ running: false }))
      if (unit.active && daemon.running && unit.pid !== null && daemon.pid === unit.pid) return
      await sleep(500)
    }
    throw new Error(`${label} did not pass its health check (daemon PID must match the unit)`)
  }

  function assertSupported() {
    if (!supported) throw new Error('The gshelld service is not supported on this platform')
  }

  return {
    status,
    healthCheck,
    async start() {
      assertSupported()
      const unit = await show()
      if (!unit.installed) {
        const fix = platform === 'win32' ? 'run setup-windows.ps1' : 'run make setup'
        throw new Error(`${label} is not installed (${fix})`)
      }
      // As setup does: retire a daemon that systemd/launchd does not own.
      if (!unit.active && (await gshell.daemonStatus()).running) await gshell.daemonStop()
      if (platform === 'linux') await systemctl('start', UNIT)
      else if (platform === 'win32') await winService('start')
      else await launchctl('load', '-w', plistPath)
      await healthCheck()
    },
    async stop() {
      assertSupported()
      if (platform === 'linux') await systemctl('stop', UNIT)
      else if (platform === 'win32') await winService('stop')
      else await launchctl('unload', plistPath)
    },
    async restart() {
      assertSupported()
      if (platform === 'linux') {
        await systemctl('restart', UNIT)
      } else if (platform === 'win32') {
        await winService('restart')
      } else {
        await launchctl('unload', plistPath).catch(() => {})
        await launchctl('load', '-w', plistPath)
      }
      await healthCheck()
    }
  }
}
