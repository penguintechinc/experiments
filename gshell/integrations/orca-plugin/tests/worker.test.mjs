import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createController } from '../src/worker.mjs'
import { LAUNCHD_LABEL, createService } from '../src/service.mjs'
import { fixture, sandbox, ID, OVERRIDES } from './helpers.mjs'

test('restart stops, resumes and confirms the new sandbox', async () => {
  const f = fixture()
  const result = await f.perform('sandbox.restart', { id: ID })
  assert.ok(result.ok, result.message)
  assert.match(result.message, /resumed as gs-000000000100/)
  assert.equal(f.did('agent.resume')[0][1].sessionId, 'sess-1')
  assert.equal(f.did('terminal.close').length, 0)
})

test('nothing is stopped when the override is missing or the session is ambiguous', async () => {
  const two = [1, 2].map((n) => ({ terminalId: `term-${n}`, agent: 'claude', sessionId: `s${n}` }))
  for (const options of [{ overrides: {} }, { agents: two }]) {
    const f = fixture(options)
    assert.equal((await f.perform('sandbox.restart', { id: ID })).ok, false)
    assert.equal(f.did('gshell stop').length, 0)
  }
})

test('a resume with no new sandbox closes that terminal', async () => {
  const f = fixture({ launches: false })
  const result = await f.perform('sandbox.restart', { id: ID })
  assert.equal(result.ok, false)
  assert.equal(result.unsafe, false)
  assert.match(result.message, /closed/)
  assert.deepEqual(f.did('terminal.close')[0][1], { terminalId: 'term-100' })
})

test('a terminal that cannot be closed is reported loudly', async () => {
  const f = fixture({ launches: false, closes: false })
  const result = await f.perform('sandbox.restart', { id: ID })
  assert.equal(result.unsafe, true)
  assert.match(result.message, /UNSANDBOXED/)
  assert.equal(f.did('notifications.show')[0][1].title, 'UNSANDBOXED AGENT MAY BE RUNNING')
})

test('a session already running is never closed', async () => {
  const f = fixture({ started: false })
  assert.equal((await f.perform('sandbox.restart', { id: ID })).ok, false)
  assert.equal(f.did('agent.resume').length, 2)
  assert.equal(f.did('terminal.close').length, 0)
})

test('start fresh runs the quoted wrapper and fails closed', async () => {
  const ok = fixture({ sandboxes: [sandbox(1, { agent: 'agy' })], agents: [{ terminalId: 'term-1', agent: 'antigravity' }] })
  assert.ok((await ok.perform('sandbox.fresh', { id: ID })).ok)
  assert.equal(ok.did('terminal.create')[0][1].command, "'/home/u/.local/bin/gshell-wrap-agy'")
  const bad = fixture({ launches: false })
  assert.equal((await bad.perform('sandbox.fresh', { id: ID })).ok, false)
  assert.equal(bad.did('terminal.close').length, 1)
})

test('one operation at a time, and bad ids are refused', async () => {
  const f = fixture()
  assert.throws(() => f.controller.actions['sandbox.stop']({ id: '--all' }))
  f.controller.actions['sandbox.stop']({ id: ID })
  assert.throws(() => f.controller.actions.clean(), /Busy/)
  await f.controller.idle()
})

test('state has rows without secrets or socket paths', async () => {
  const chat = sandbox(2, { orca: { pane_key: null } })
  const state = await fixture({ sandboxes: [sandbox(1), chat] }).controller.state()
  assert.equal(state.sandboxes.length, 1)
  assert.equal(state.nativeChatRunning, 1)
  assert.ok(state.sandboxes[0].canRestart)
  assert.ok(!/sock|hmac|abcd/.test(JSON.stringify(state)))
})

test('service restart needs the confirmed list', async () => {
  const f = fixture()
  assert.equal((await f.perform('service.restart', { expected: [] })).ok, false)
  assert.equal(f.did('gshell stop').length, 0)
  assert.equal(f.did('systemctl --user restart').length, 0)
})

test('service restart stops, restarts, then resumes', async () => {
  const f = fixture()
  const result = await f.perform('service.restart', { expected: [ID] })
  assert.ok(result.ok, result.message)
  assert.deepEqual(f.world.storage.pendingResume, [])
  const order = f.world.log.map((e) => e.join(' ')).join('\n')
  assert.ok(order.indexOf(`gshell stop ${ID}`) < order.indexOf('--user restart'))
  assert.ok(order.indexOf('--user restart') < order.indexOf('agent.resume'))
})

test('a partial failure keeps the session for Resume remaining', async () => {
  const sandboxes = [sandbox(1), sandbox(2, { agent: 'codex' }), sandbox(3, { orca: null })]
  const agents = [
    { terminalId: 'term-1', agent: 'claude', sessionId: 's1' },
    { terminalId: 'term-2', agent: 'codex', sessionId: 's2' }
  ]
  const options = { sandboxes, agents, overrides: { ...OVERRIDES } }
  const f = fixture(options)
  const ids = sandboxes.map((s) => s.sandbox_id)
  // The override disappears after the list is built, so only codex fails to resume.
  let reads = 0
  Object.defineProperty(options.overrides, 'codex', {
    get: () => (reads++ === 0 ? OVERRIDES.codex : undefined)
  })
  const result = await f.perform('service.restart', { expected: ids })
  assert.equal(result.ok, false)
  assert.match(result.message, /NOT resumed \(session s2\)/)
  assert.match(result.message, /000000000003: stopped, not resumable/)
  assert.deepEqual(f.world.storage.pendingResume.map((p) => p.sessionId), ['s2'])
})

test('service stop stops sandboxes but leaves native chat', async () => {
  const chat = sandbox(2, { orca: { pane_key: null } })
  const f = fixture({ sandboxes: [sandbox(1), chat] })
  assert.ok((await f.perform('service.stop', { expected: [ID, chat.sandbox_id] })).ok)
  assert.deepEqual(f.did('gshell stop').map((e) => e[2]), [ID])
  assert.equal(f.did('systemctl --user stop').length, 1)
})

test('start retires an unsupervised daemon and checks the unit PID', async () => {
  const f = fixture()
  f.world.unit = { active: false, pid: 0 }
  assert.ok((await f.perform('service.start')).ok)
  assert.equal(f.did('gshell daemon').filter((e) => e[2] === 'stop').length, 1)
})

test('palette stop does not run while sandboxes are running', async () => {
  const f = fixture()
  assert.match(await f.controller.serviceCommand('stop'), /confirm/)
  assert.equal(f.did('systemctl --user stop').length, 0)
})

test('Resume remaining does not resume a sandbox that is still running', async () => {
  const f = fixture()
  f.world.storage.pendingResume = [{ sandboxId: ID, agent: 'claude', workspaceId: 'ws1', sessionId: 's' }]
  assert.ok((await f.perform('resume.remaining')).ok)
  assert.equal(f.did('agent.resume').length, 0)
})

test('windows controller uses gwshell.exe, quotes .cmd wrapper, skips host isAlive, and manages WSL service', async () => {
  const calls = []
  const winWrap = 'C:\\Users\\Alice\\AppData\\Local\\gwshell\\bin\\gwshell-wrap-claude.cmd'
  const sandboxes = [sandbox(1, { workdir: 'C:\\Users\\Alice\\proj' })]
  let aliveChecks = 0
  let svcActive = true
  let svcPid = 55
  const storage = {}
  const host = {
    has: () => true,
    async call(method, params) {
      calls.push([method, params])
      if (method === 'workspace.list') return { workspaces: [{ id: 'ws1', name: 'win-proj', hostId: 'local' }] }
      if (method === 'agents.list') return { agents: [{ terminalId: 'term-1', agent: 'claude', sessionId: 's-win' }] }
      if (method === 'terminal.create') {
        sandboxes.push(sandbox(100, { agent: 'claude', workdir: 'C:\\Users\\Alice\\proj' }))
        return { terminalId: 'term-100' }
      }
      return {}
    }
  }
  async function run(file, args) {
    calls.push([file, ...args])
    if (args[0] === 'ps') return JSON.stringify(sandboxes)
    if (args[0] === 'stop') {
      const target = sandboxes.find((s) => s.sandbox_id === args[1])
      if (target) Object.assign(target, { status: 'stopped', pid: null })
      return ''
    }
    if (args[0] === 'service' && args[1] === 'show') {
      return `LoadState=loaded\nActiveState=${svcActive ? 'active' : 'inactive'}\nMainPID=${svcPid}\n`
    }
    if (args[0] === 'service') {
      svcActive = args[1] !== 'stop'
      svcPid = svcActive ? 77 : 0
      return ''
    }
    if (args[0] === 'daemon' && args[1] === 'status') {
      return `gshelld running: pid=${svcPid} version=0.1.0 active_sandboxes=0`
    }
    return ''
  }
  const orca = {
    host,
    storage: {
      get: async (k) => storage[k] ?? null,
      set: async (k, v) => void (storage[k] = structuredClone(v)),
      delete: async (k) => void delete storage[k]
    },
    settings: { get: async () => undefined },
    panels: { post: () => {} },
    log: () => {}
  }
  const ctrl = createController(orca, {
    run,
    sleep: async () => {},
    readOverrides: async () => ({ claude: winWrap }),
    home: 'C:\\Users\\Alice',
    env: { LOCALAPPDATA: 'C:\\Users\\Alice\\AppData\\Local', APPDATA: 'C:\\Users\\Alice\\AppData\\Roaming' },
    platform: 'win32',
    isAlive: () => {
      aliveChecks++
      return true
    },
    timing: () => ({ confirmMs: 3, exitMs: 3, stepMs: 1, resumeTries: 2 })
  })
  const st = await ctrl.state()
  assert.equal(st.service.supported, true)
  assert.equal(st.service.active, true)
  assert.equal(st.sandboxes[0].canRestart, true)
  assert.equal(st.sandboxes[0].name, 'win-proj')
  assert.ok(calls.some((c) => c[0].endsWith('\\gwshell.exe') && c[1] === 'service' && c[2] === 'show'))

  ctrl.actions['sandbox.fresh']({ id: ID })
  await ctrl.idle()
  assert.equal(aliveChecks, 0)
  const createCall = calls.find((c) => c[0] === 'terminal.create')
  assert.equal(createCall[1].command, `"${winWrap}"`)

  ctrl.actions['service.restart']({ expected: [] })
  await ctrl.idle()
  svcActive = false
  ctrl.actions['service.stop']({ expected: [sandboxes[1].sandbox_id] })
  await ctrl.idle()
  assert.ok(calls.some((c) => c[1] === 'service' && c[2] === 'stop'))
})

test('macos launchd service start retires unsupervised daemon, restarts, and checks PID', async () => {
  const calls = []
  let loadedPid = null
  let daemonRunning = true
  let daemonPid = 22
  const gshell = {
    daemonStatus: async () => (daemonRunning ? { running: true, pid: daemonPid, version: '0.2.0' } : { running: false }),
    daemonStop: async () => {
      calls.push(['daemon.stop'])
      daemonRunning = false
    }
  }
  const run = async (file, args) => {
    calls.push([file, ...args])
    if (file === 'launchctl' && args[0] === 'list') {
      if (loadedPid === null) throw Object.assign(new Error('not loaded'), { exitCode: 113 })
      return `{\n  "Label" = "${LAUNCHD_LABEL}";\n  "PID" = ${loadedPid};\n}`
    }
    if (file === 'launchctl' && args[0] === 'load') {
      loadedPid = 88
      daemonRunning = true
      daemonPid = 88
      return ''
    }
    if (file === 'launchctl' && args[0] === 'unload') {
      loadedPid = null
      daemonRunning = false
      return ''
    }
    return ''
  }
  const svc = createService({
    run,
    gshell,
    sleep: async () => {},
    home: '/Users/alice',
    env: {},
    fileExists: () => true,
    platform: 'darwin',
    attempts: 3
  })
  await svc.start()
  assert.deepEqual(calls[1], ['daemon.stop'])
  assert.deepEqual(calls[2], [
    'launchctl',
    'load',
    '-w',
    '/Users/alice/Library/LaunchAgents/io.penguintech.gshelld.plist'
  ])
  const st = await svc.status()
  assert.equal(st.supported, true)
  assert.equal(st.active, true)
  assert.equal(st.pid, 88)
  assert.equal(st.version, '0.2.0')
  await svc.restart()
  assert.ok(calls.some((c) => c[0] === 'launchctl' && c[1] === 'unload'))
})

test('service.reload calls gshell daemon reload without stopping sandboxes', async () => {
  const f = fixture()
  const result = await f.perform('service.reload')
  assert.equal(result.ok, true)
  assert.match(result.message, /policies_reloaded=1/)
  assert.equal(f.did('gshell daemon reload').length, 1)
  assert.equal(f.did('gshell stop').length, 0)
})

test('sandboxes.upgrade stops and resumes only resumable outdated sandboxes', async () => {
  const outdatedResumable = sandbox(1, { outdated: true, outdated_reason: 'gshell-guest changed' })
  const outdatedUnlinked = sandbox(2, { agent: 'codex', orca: null, outdated: true, outdated_reason: 'legacy' })
  const upToDate = sandbox(3, { agent: 'agy', outdated: false })
  const agents = [
    { terminalId: 'term-1', agent: 'claude', sessionId: 's1' },
    { terminalId: 'term-3', agent: 'antigravity', sessionId: 's3' }
  ]
  const f = fixture({ sandboxes: [outdatedResumable, outdatedUnlinked, upToDate], agents })
  const st = await f.controller.state()
  assert.deepEqual(st.outdatedIds, [outdatedResumable.sandbox_id, outdatedUnlinked.sandbox_id])
  assert.deepEqual(st.resumableOutdatedIds, [outdatedResumable.sandbox_id])

  const stale = await f.perform('sandboxes.upgrade', { expected: [outdatedResumable.sandbox_id] })
  assert.equal(stale.ok, false)
  assert.match(stale.message, /changed/)
  assert.equal(f.did('gshell stop').length, 0)

  const res = await f.perform('sandboxes.upgrade', {
    expected: [outdatedResumable.sandbox_id, outdatedUnlinked.sandbox_id]
  })
  assert.equal(res.ok, true, res.message)
  assert.match(res.message, /upgraded to gs-000000000100/)
  assert.match(res.message, /000000000002: left running/)
  assert.deepEqual(f.did('gshell stop').map((e) => e[2]), [outdatedResumable.sandbox_id])
  assert.deepEqual(f.world.storage.pendingResume, [])
})

test('sandboxes.upgrade keeps failed resumptions in pendingResume', async () => {
  const s1 = sandbox(1, { outdated: true })
  const s2 = sandbox(2, { agent: 'codex', outdated: true })
  const agents = [
    { terminalId: 'term-1', agent: 'claude', sessionId: 's1' },
    { terminalId: 'term-2', agent: 'codex', sessionId: 's2' }
  ]
  const options = { sandboxes: [s1, s2], agents, overrides: { ...OVERRIDES } }
  const f = fixture(options)
  let reads = 0
  Object.defineProperty(options.overrides, 'codex', {
    get: () => (reads++ === 0 ? OVERRIDES.codex : undefined)
  })
  const res = await f.perform('sandboxes.upgrade', { expected: [s1.sandbox_id, s2.sandbox_id] })
  assert.equal(res.ok, false)
  assert.match(res.message, /NOT resumed \(session s2\)/)
  assert.deepEqual(f.world.storage.pendingResume.map((p) => p.sessionId), ['s2'])
})
