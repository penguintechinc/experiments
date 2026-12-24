import assert from 'node:assert/strict'
import { test } from 'node:test'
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
