// The one hard-coded systemd user unit.
export const UNIT = 'penguintech-gshelld.service'

export function createService({ run, gshell, sleep, platform = process.platform, attempts = 20 }) {
  const supported = platform === 'linux'
  const systemctl = (...args) => run('systemctl', ['--user', ...args], { timeout: 60_000 })

  async function show() {
    if (!supported) return { supported: false, installed: false, active: false, pid: null }
    const out = await systemctl('show', '-p', 'LoadState,ActiveState,MainPID', UNIT)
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

  async function status() {
    const unit = await show()
    let version = null
    if (unit.active) version = (await gshell.daemonStatus().catch(() => null))?.version ?? null
    return { ...unit, version }
  }

  /** The daemon answering on the socket must be the unit's main process. */
  async function healthCheck() {
    for (let i = 0; i < attempts; i++) {
      const unit = await show()
      const daemon = await gshell.daemonStatus().catch(() => ({ running: false }))
      if (unit.active && daemon.running && unit.pid !== null && daemon.pid === unit.pid) return
      await sleep(500)
    }
    throw new Error(`${UNIT} did not pass its health check (daemon PID must match the unit)`)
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
      if (!unit.installed) throw new Error(`${UNIT} is not installed (run make setup)`)
      // As setup does: retire a daemon that systemd does not own.
      if (!unit.active && (await gshell.daemonStatus()).running) await gshell.daemonStop()
      await systemctl('start', UNIT)
      await healthCheck()
    },
    async stop() {
      assertSupported()
      await systemctl('stop', UNIT)
    },
    async restart() {
      assertSupported()
      await systemctl('restart', UNIT)
      await healthCheck()
    }
  }
}
