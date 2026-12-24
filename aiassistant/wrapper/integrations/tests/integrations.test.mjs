import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createServer as createTcpServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { after, describe, it } from 'node:test'
import { createServer as createTlsServer } from 'node:tls'
import { pathToFileURL } from 'node:url'

const INTEGRATIONS_DIR = resolve(import.meta.dirname, '..')
const tempDirs = []

function makeTempDir(prefix) {
  const dir = mkdtempSync(join(tmpdir(), prefix))
  tempDirs.push(dir)
  return dir
}

after(() => {
  for (const dir of tempDirs) {
    rmSync(dir, { recursive: true, force: true })
  }
})

function readJson(relPath) {
  return JSON.parse(readFileSync(join(INTEGRATIONS_DIR, relPath), 'utf8'))
}

function runShellWithoutAa(command, stdinJson = '{"hook_event_name":"Test"}') {
  const stdout = execFileSync('/bin/sh', ['-c', command], {
    input: stdinJson,
    encoding: 'utf8',
    env: { PATH: '/usr/bin:/bin', HOME: tmpdir() },
    timeout: 5_000,
  })
  assert.ok(stdout.trim().length > 0, `hook stdout must never be empty for: ${command}`)
  return JSON.parse(stdout)
}

function encodeServerWsTextFrame(text) {
  const payload = Buffer.from(text, 'utf8')
  const len = payload.byteLength
  let header
  if (len < 126) {
    header = Buffer.from([0x81, len])
  } else if (len <= 65535) {
    header = Buffer.allocUnsafe(4)
    header[0] = 0x81
    header[1] = 126
    header.writeUInt16BE(len, 2)
  } else {
    header = Buffer.allocUnsafe(10)
    header[0] = 0x81
    header[1] = 127
    header.writeUInt32BE(0, 2)
    header.writeUInt32BE(len, 6)
  }
  return Buffer.concat([header, payload])
}

async function createMockWssEdgeServer(tempDir, expectedJwt, onRoute) {
  const keyPath = join(tempDir, 'test-edge.key')
  const certPath = join(tempDir, 'test-edge-ca.pem')
  execFileSync(
    'openssl',
    [
      'req',
      '-x509',
      '-newkey',
      'ec',
      '-pkeyopt',
      'ec_paramgen_curve:prime256v1',
      '-nodes',
      '-days',
      '1',
      '-subj',
      '/CN=Agentic Assistant Test Edge',
      '-addext',
      'basicConstraints=CA:TRUE',
      '-addext',
      'subjectAltName=IP:127.0.0.1,DNS:localhost',
      '-keyout',
      keyPath,
      '-out',
      certPath,
    ],
    { stdio: 'pipe' },
  )

  const sockets = new Set()
  const server = createTlsServer(
    {
      key: readFileSync(keyPath),
      cert: readFileSync(certPath),
    },
    socket => {
      sockets.add(socket)
      socket.on('close', () => sockets.delete(socket))
      let upgraded = false
      let buf = Buffer.alloc(0)
      const fragments = []

      const pumpFrames = async () => {
        while (buf.length >= 2) {
          const b0 = buf[0]
          const b1 = buf[1]
          const fin = (b0 & 0x80) !== 0
          const opcode = b0 & 0x0f
          const masked = (b1 & 0x80) !== 0
          let len = b1 & 0x7f
          let off = 2
          if (len === 126) {
            if (buf.length < off + 2) return
            len = buf.readUInt16BE(off)
            off += 2
          } else if (len === 127) {
            if (buf.length < off + 8) return
            len = buf.readUInt32BE(off + 4)
            off += 8
          }
          let maskKey = null
          if (masked) {
            if (buf.length < off + 4) return
            maskKey = buf.subarray(off, off + 4)
            off += 4
          }
          if (buf.length < off + len) return
          const raw = buf.subarray(off, off + len)
          buf = buf.subarray(off + len)
          const payload = Buffer.allocUnsafe(len)
          for (let i = 0; i < len; i += 1) {
            payload[i] = maskKey ? raw[i] ^ maskKey[i % 4] : raw[i]
          }
          if (opcode === 0x8) {
            socket.end(Buffer.from([0x88, 0x00]))
            return
          }
          if (opcode === 0x9) {
            socket.write(Buffer.concat([Buffer.from([0x8a, payload.length]), payload]))
            continue
          }
          if (opcode === 0x1 || opcode === 0x0) {
            fragments.push(payload)
            if (!fin) continue
            const msgText = Buffer.concat(fragments.splice(0)).toString('utf8')
            const req = JSON.parse(msgText)
            const reply = await onRoute(req.route, req.payload || {})
            const responseObj = {
              id: req.id,
              status: reply.status ?? 200,
              ...(reply.data !== undefined ? { data: reply.data } : {}),
              ...(reply.error !== undefined ? { error: reply.error } : {}),
            }
            socket.write(encodeServerWsTextFrame(JSON.stringify(responseObj)))
          }
        }
      }

      socket.on('data', chunk => {
        buf = Buffer.concat([buf, chunk])
        if (!upgraded) {
          const idx = buf.indexOf('\r\n\r\n')
          if (idx === -1) return
          const headerBlock = buf.subarray(0, idx).toString('utf8')
          buf = buf.subarray(idx + 4)
          const lines = headerBlock.split('\r\n')
          const hdrs = new Map()
          for (const line of lines.slice(1)) {
            const c = line.indexOf(':')
            if (c > 0) hdrs.set(line.slice(0, c).trim().toLowerCase(), line.slice(c + 1).trim())
          }
          if (hdrs.has('origin')) {
            socket.end('HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
            return
          }
          if (hdrs.get('authorization') !== `Bearer ${expectedJwt}`) {
            socket.end('HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n')
            return
          }
          const wsKey = hdrs.get('sec-websocket-key') || ''
          const accept = createHash('sha1')
            .update(`${wsKey}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
            .digest('base64')
          socket.write(
            `HTTP/1.1 101 Switching Protocols\r\n` +
              `Upgrade: websocket\r\n` +
              `Connection: Upgrade\r\n` +
              `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
          )
          upgraded = true
        }
        void pumpFrames()
      })
    },
  )

  await new Promise(r => server.listen(0, '127.0.0.1', r))
  const port = server.address().port
  return {
    endpoint: `wss://127.0.0.1:${port}/v1/ws`,
    caPath: certPath,
    async close() {
      for (const s of sockets) s.destroy()
      await new Promise(r => server.close(r))
    },
  }
}

async function allocateClosedPort() {
  const srv = createTcpServer()
  await new Promise(r => srv.listen(0, '127.0.0.1', r))
  const port = srv.address().port
  await new Promise(r => srv.close(r))
  return port
}

describe('hook manifests and schemas', () => {
  it('claude hooks-template wires all 9 events (including SubagentStart/SubagentStop) and falls back to {} when aia is absent', () => {
    const manifest = readJson('claude/hooks-template.json')
    const events = [
      'SessionStart',
      'UserPromptSubmit',
      'PreToolUse',
      'PostToolUse',
      'PreCompact',
      'PostCompact',
      'Stop',
      'SubagentStart',
      'SubagentStop',
    ]
    assert.deepEqual(Object.keys(manifest.hooks), events)
    for (const ev of events) {
      const cmd = manifest.hooks[ev][0].hooks[0].command
      assert.match(cmd, new RegExp(`aia hook claude ${ev}`))
      assert.deepEqual(runShellWithoutAa(cmd), {})
    }
  })

  it('codex hooks-template wires Codex 0.173.0 schema + README documents [hooks.state]', () => {
    const manifest = readJson('codex/hooks-template.json')
    const events = [
      'SessionStart',
      'UserPromptSubmit',
      'PreToolUse',
      'PostToolUse',
      'PreCompact',
      'PostCompact',
      'Stop',
    ]
    assert.deepEqual(Object.keys(manifest.hooks), events)
    for (const ev of events) {
      const cmd = manifest.hooks[ev][0].hooks[0].command
      assert.match(cmd, new RegExp(`aia hook codex ${ev}`))
      assert.deepEqual(runShellWithoutAa(cmd), {})
    }
    const readme = readFileSync(join(INTEGRATIONS_DIR, 'codex/README.md'), 'utf8')
    assert.match(readme, /\[hooks\.state\]/)
    assert.match(readme, /SHA-256/i)
    assert.match(readme, /aia hooks install/)
  })

  it('antigravity hooks-template matches 1.5.27 protojson layout and never emits empty stdout', () => {
    const manifest = readJson('antigravity/hooks-template.json')
    const suite = manifest['agentic-assistant']
    assert.ok(suite && typeof suite === 'object')
    assert.deepEqual(Object.keys(suite), [
      'SessionStart',
      'PreInvocation',
      'PreToolUse',
      'PostToolUse',
      'PostInvocation',
      'Stop',
    ])

    for (const flatEv of ['SessionStart', 'PreInvocation', 'PostInvocation', 'Stop']) {
      const cmd = suite[flatEv][0].command
      assert.match(cmd, new RegExp(`aia hook antigravity ${flatEv}`))
      assert.deepEqual(runShellWithoutAa(cmd), {})
    }

    assert.equal(suite.PreToolUse[0].matcher, '.*')
    assert.deepEqual(runShellWithoutAa(suite.PreToolUse[0].hooks[0].command), {
      decision: 'allow',
    })

    assert.equal(suite.PostToolUse[0].matcher, '.*')
    assert.deepEqual(runShellWithoutAa(suite.PostToolUse[0].hooks[0].command), {})
  })

  it('claude mod types use assigned_to and EA/TPM/handoff/activity fields', () => {
    const dts = readFileSync(join(INTEGRATIONS_DIR, 'claude/mod/types/index.d.ts'), 'utf8')
    assert.match(dts, /\bassigned_to\?:/)
    assert.doesNotMatch(dts, /\bassignee\?:/)
    assert.match(dts, /\bea_enabled:\s*boolean/)
    assert.match(dts, /\btpm_enabled:\s*boolean/)
    assert.match(dts, /\bhandoffs:\s*HandoffItem\[\]/)
    assert.match(dts, /\bactivities:\s*PaneActivity\[\]/)
  })

  it('orca-plugin manifest and inline panel script validate cleanly', () => {
    const manifest = readJson('orca-plugin/orca-plugin.json')
    assert.equal(manifest.manifestVersion, 2)
    assert.equal(manifest.id, 'agentic-assistant')
    assert.equal(manifest.execution, 'trusted-worker')
    assert.deepEqual(
      manifest.contributes.commands.map(c => c.id),
      [
        'agentic-assistant.start-server',
        'agentic-assistant.status',
        'agentic-assistant.toggle-ea',
        'agentic-assistant.toggle-tpm',
        'agentic-assistant.handoff',
      ],
    )
    assert.equal(manifest.contributes.panels[0].id, 'agentic-assistant')
    assert.equal(manifest.contributes.statusBarItems.length, 1)
    assert.deepEqual(
      manifest.contributes.hooks.map(h => h.event),
      ['agent.prompt.before', 'agent.tool.before', 'agent.tool.after'],
    )

    const html = readFileSync(join(INTEGRATIONS_DIR, 'orca-plugin/panel/index.html'), 'utf8')
    const scriptMatch = html.match(/<script>([\s\S]*?)<\/script>/)
    assert.ok(scriptMatch, 'panel/index.html must contain an inline <script>')
    assert.doesNotMatch(html, /<iframe/i, 'Orca panel must NOT use iframe (blocked by frame-src sandbox)')
    assert.doesNotMatch(scriptMatch[1], /\bfetch\s*\(/, 'Orca panel must route all API calls through orca.plugin.request')
    // Parses JS syntax cleanly without executing DOM queries.
    new Function(scriptMatch[1])
    assert.doesNotMatch(html, /grid-template-columns:\s*repeat\(2/, 'Orca Kanban sidebar must use stacked rows, not a multi-column grid')
    assert.match(html, /http:\/\/127\.0\.0\.1:3847/)
    assert.match(html, /startServer/)
    assert.match(html, /toggleMode/)
    assert.match(html, /getSnapshot/)
    assert.match(html, /importTodoPlan/)
    assert.match(html, /label:\s*'Todo'/)
    assert.match(html, /label:\s*'In Progress'/)
    assert.match(html, /label:\s*'Review'/)
    assert.match(html, /label:\s*'Done'/)
  })
})

describe('orca-plugin worker runtime', () => {
  it('verifies /api/v1/health status === ok (never res.status < 500) and forwards ORCA_PANE_KEY hooks over authenticated WSS', async () => {
    const temp = makeTempDir('aa-orca-rt-')
    const distDir = join(temp, 'dist')
    const testJwt = 'test-orca-edge-jwt'

    writeFileSync(
      join(temp, 'tsconfig.json'),
      JSON.stringify({
        compilerOptions: {
          target: 'ES2022',
          module: 'NodeNext',
          moduleResolution: 'NodeNext',
          rootDir: join(INTEGRATIONS_DIR, 'orca-plugin/src'),
          outDir: distDir,
          strict: false,
          skipLibCheck: true,
          paths: {
            'orca/worker': [
              join(INTEGRATIONS_DIR, 'orca-plugin/types/orca-worker-fallback.d.ts'),
            ],
            'node:*': [
              join(INTEGRATIONS_DIR, 'orca-plugin/types/node-builtins.d.ts'),
            ],
          },
        },
        files: [join(INTEGRATIONS_DIR, 'orca-plugin/src/worker.ts')],
      }),
    )
    execFileSync('tsc', ['-p', join(temp, 'tsconfig.json')], { stdio: 'pipe' })
    writeFileSync(join(distDir, 'package.json'), '{"type":"module"}')

    const workerMod = await import(pathToFileURL(join(distDir, 'worker.js')).href)

    // 1. HTTP server returning 404 on /api/v1/health, then non-ok JSON, then {"status":"ok"}.
    let modeState = { ea_enabled: true, tpm_enabled: true }
    let healthMode = 'not_found'
    const capturedHttpHandoffs = []
    const httpServer = createServer((req, res) => {
      const rawUrl = (req.url || '').split('?')[0]
      if (rawUrl === '/api/v1/health') {
        if (healthMode === 'not_found') {
          res.writeHead(404, { 'content-type': 'application/json' })
          res.end(JSON.stringify({ error: 'missing' }))
          return
        }
        if (healthMode === 'degraded') {
          res.writeHead(200, { 'content-type': 'application/json' })
          res.end(JSON.stringify({ status: 'starting' }))
          return
        }
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ status: 'ok', ...modeState }))
        return
      }
      if (rawUrl === '/api/v1/boards' && req.method === 'GET') {
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(
          JSON.stringify({
            boards: [{ id: 'b1', name: 'agentic-assistant', repo: 'penguintechinc/agentic-assistant' }],
          }),
        )
        return
      }
      if (rawUrl === '/api/v1/tasks' && req.method === 'GET') {
        const recentIso = new Date(Date.now() - 60_000).toISOString()
        const staleIso = new Date(Date.now() - 360_000).toISOString()
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(
          JSON.stringify({
            done_retention_secs: 300,
            tasks: [
              { id: 't-active', board_id: 'b1', title: 'Active card', status: 'in_progress', updated_at: recentIso },
              { id: 't-done-fresh', board_id: 'b1', title: 'Fresh done card', status: 'done', expires_in_secs: 240, updated_at: recentIso },
              { id: 't-done-stale', board_id: 'b1', title: 'Expired done card', status: 'done', updated_at: staleIso },
            ],
          }),
        )
        return
      }
      if (rawUrl === '/api/v1/tasks' && req.method === 'POST') {
        const chunks = []
        req.on('data', c => chunks.push(c))
        req.on('end', () => {
          const parsed = JSON.parse(Buffer.concat(chunks).toString('utf8'))
          res.writeHead(201, { 'content-type': 'application/json' })
          res.end(
            JSON.stringify({
              task: { id: 't-created', board_id: parsed.board_id || 'b1', title: parsed.title, status: parsed.status || 'todo' },
            }),
          )
        })
        return
      }
      if (rawUrl === '/api/v1/tasks/t-active' && req.method === 'PATCH') {
        const chunks = []
        req.on('data', c => chunks.push(c))
        req.on('end', () => {
          const parsed = JSON.parse(Buffer.concat(chunks).toString('utf8'))
          res.writeHead(200, { 'content-type': 'application/json' })
          res.end(JSON.stringify({ task: { id: 't-active', board_id: 'b1', title: 'Active card', status: parsed.status || 'done' } }))
        })
        return
      }
      if (rawUrl === '/api/v1/boards/b1/import-todo-plan' && req.method === 'POST') {
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ ok: true, message: 'Imported .TODO and .PLAN', report: { created_count: 2 } }))
        return
      }
      if (rawUrl === '/api/v1/activities' && req.method === 'GET') {
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ activities: [] }))
        return
      }
      if (rawUrl === '/api/v1/handoffs' && req.method === 'GET') {
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ handoffs: [] }))
        return
      }
      if (rawUrl === '/api/v1/modes' && req.method === 'POST') {
        const chunks = []
        req.on('data', c => chunks.push(c))
        req.on('end', () => {
          const parsed = JSON.parse(Buffer.concat(chunks).toString('utf8'))
          modeState = {
            ea_enabled: Boolean(parsed.ea_enabled),
            tpm_enabled: Boolean(parsed.tpm_enabled),
          }
          res.writeHead(200, { 'content-type': 'application/json' })
          res.end(JSON.stringify(modeState))
        })
        return
      }
      if (req.url === '/api/v1/handoffs' && req.method === 'POST') {
        const chunks = []
        req.on('data', c => chunks.push(c))
        req.on('end', () => {
          capturedHttpHandoffs.push(JSON.parse(Buffer.concat(chunks).toString('utf8')))
          res.writeHead(201, { 'content-type': 'application/json' })
          res.end(JSON.stringify({ ok: true }))
        })
        return
      }
      res.writeHead(404).end()
    })
    await new Promise(r => httpServer.listen(0, '127.0.0.1', r))
    const baseUrl = `http://127.0.0.1:${httpServer.address().port}`

    const edgeRequests = []
    const wssEdge = await createMockWssEdgeServer(temp, testJwt, (route, payload) => {
      if (route === 'health') {
        return { status: 200, data: { status: 'ok' } }
      }
      edgeRequests.push({ route, payload })
      if (route === 'hook' && payload.prompt_text === 'deny-me') {
        return { status: 200, data: { allow: false, block_reason: 'policy denied' } }
      }
      return { status: 200, data: { allow: true, ok: true } }
    })

    const prevEdgeUrl = process.env.AA_EDGE_URL
    const prevEdgeCa = process.env.AA_EDGE_TLS_CA
    const prevEdgeJwt = process.env.AA_EDGE_JWT
    const prevPane = process.env.ORCA_PANE_KEY
    process.env.AA_EDGE_URL = wssEdge.endpoint
    process.env.AA_EDGE_TLS_CA = wssEdge.caPath
    process.env.AA_EDGE_JWT = testJwt
    process.env.ORCA_PANE_KEY = 'orca-pane-42'

    try {
      // 404 MUST return false (regression guard against old res.status < 500 bug)
      assert.equal(await workerMod.isServerRunning(baseUrl), false)
      healthMode = 'degraded'
      assert.equal(await workerMod.isServerRunning(baseUrl), false)
      healthMode = 'ok'
      assert.equal(await workerMod.isServerRunning(baseUrl), true)

      const commands = new Map()
      const panelHandlers = new Map()
      const hooks = new Map()
      const statusBarUpdates = []
      const logs = []

      const fakeOrca = {
        commands: {
          register: (id, fn) => {
            commands.set(id, fn)
            return { dispose() {} }
          },
        },
        hooks: {
          on: (name, fn) => {
            hooks.set(name, fn)
            return { dispose() {} }
          },
        },
        panels: {
          handle: (name, fn) => {
            panelHandlers.set(name, fn)
            return { dispose() {} }
          },
          post: () => {},
        },
        settings: {
          get: async () => ({ url: baseUrl, autoStart: false }),
        },
        host: {
          has: m => m === 'statusBar.update' || m === 'workspace.readContext',
          call: async (m, params) => {
            if (m === 'statusBar.update') {
              statusBarUpdates.push(params)
              return { ok: true }
            }
            if (m === 'workspace.readContext') {
              return {
                workspaceId: 'ws-1',
                branch: 'release/v0.1.X',
                displayName: 'agentic-assistant',
                terminals: [{ id: 'term-1', title: 'codex' }],
              }
            }
            return null
          },
        },
        log: msg => logs.push(msg),
      }

      workerMod.default(fakeOrca)

      const cfg = await panelHandlers.get('getConfig')(undefined, {})
      assert.equal(cfg.running, true)
      assert.equal(cfg.edgeRunning, true)
      assert.equal(cfg.ea_enabled, true)
      assert.equal(cfg.tpm_enabled, true)
      assert.ok(statusBarUpdates.some(u => u.text === 'AA: EA+TPM'))

      const toggled = await commands.get('agentic-assistant.toggle-ea')(undefined, {
        signal: new AbortController().signal,
      })
      assert.match(toggled, /EA OFF/)
      assert.ok(statusBarUpdates.some(u => u.text === 'AA: TPM'))

      const nextSentinel = ev => ({ nextEvent: ev })
      const allowed = await hooks.get('agent.prompt.before')(
        { agent: 'claude', terminalId: 'term-1', prompt: 'hello', inputKind: 'driving' },
        nextSentinel,
      )
      assert.equal(allowed.nextEvent.prompt, 'hello')

      const denied = await hooks.get('agent.prompt.before')(
        { agent: 'claude', terminalId: 'term-1', prompt: 'deny-me', inputKind: 'driving' },
        nextSentinel,
      )
      assert.deepEqual(denied, { deny: 'policy denied' })

      await hooks.get('agent.tool.before')(
        { agent: 'claude', workspaceId: 'ws-1', terminalId: 'term-1', tool: 'Edit', input: {} },
        nextSentinel,
      )
      await hooks.get('agent.tool.after')(
        { agent: 'claude', workspaceId: 'ws-1', terminalId: 'term-1', tool: 'Edit', input: {}, output: 'ok' },
        nextSentinel,
      )

      assert.ok(edgeRequests.some(r => r.route === 'hook' && r.payload.orca_pane_key === 'orca-pane-42'))

      await commands.get('agentic-assistant.handoff')(undefined, {
        signal: new AbortController().signal,
      })
      assert.ok(edgeRequests.some(r => r.route === 'handoffs' && r.payload.from_pane_id === 'orca-pane-42'))
      assert.equal(capturedHttpHandoffs.length, 0)

      // Negative JWT rejection check
      process.env.AA_EDGE_JWT = 'invalid-orca-jwt'
      await assert.rejects(
        () => workerMod.requestEdgeWs('health'),
        err => err instanceof workerMod.EdgeAuthError && err.status === 401,
      )
      assert.equal(await workerMod.isEdgeRunning(), false)
      process.env.AA_EDGE_JWT = testJwt

      // Native Kanban RPCs + 5-minute Done filtering (`filterActiveTasks`)
      const snap = await panelHandlers.get('getSnapshot')({}, {})
      assert.equal(snap.running, true)
      assert.equal(snap.activeBoardId, 'b1')
      assert.equal(snap.done_retention_secs, 300)
      assert.ok(snap.tasks.some(t => t.id === 't-done-fresh'), 'recent done task within 5m must stay visible')
      assert.ok(!snap.tasks.some(t => t.id === 't-done-stale'), 'expired done task >5m must age off')

      const createdTask = await panelHandlers.get('createTask')(
        { board_id: 'b1', title: 'New Orca card', status: 'todo' },
        {},
      )
      assert.equal(createdTask.ok, true)
      assert.equal(createdTask.task.title, 'New Orca card')

      const movedTask = await panelHandlers.get('updateTask')(
        { id: 't-active', status: 'done' },
        {},
      )
      assert.equal(movedTask.ok, true)
      assert.equal(movedTask.task.status, 'done')

      const importedPlan = await panelHandlers.get('importTodoPlan')({ board_id: 'b1' }, {})
      assert.equal(importedPlan.ok, true)
      assert.equal(importedPlan.report.created_count, 2)

      workerMod.deactivate()
    } finally {
      if (prevEdgeUrl === undefined) delete process.env.AA_EDGE_URL
      else process.env.AA_EDGE_URL = prevEdgeUrl
      if (prevEdgeCa === undefined) delete process.env.AA_EDGE_TLS_CA
      else process.env.AA_EDGE_TLS_CA = prevEdgeCa
      if (prevEdgeJwt === undefined) delete process.env.AA_EDGE_JWT
      else process.env.AA_EDGE_JWT = prevEdgeJwt
      if (prevPane === undefined) delete process.env.ORCA_PANE_KEY
      else process.env.ORCA_PANE_KEY = prevPane
      await wssEdge.close()
      await new Promise(r => httpServer.close(r))
    }
  })
})

describe('opencode-plugin runtime over authenticated WSS', () => {
  it('handles all lifecycle hooks, delta system transform, state_anchor compaction, collision warnings, and native tool with zero child spawns', async () => {
    const temp = makeTempDir('aa-oc-rt-')
    const distDir = join(temp, 'dist')
    const testJwt = 'test-opencode-edge-jwt'

    // Provide minimal @opencode-ai/plugin runtime shim so node executes transpiled TS directly.
    const shimDir = join(temp, 'node_modules/@opencode-ai/plugin')
    execFileSync('mkdir', ['-p', shimDir])
    writeFileSync(
      join(shimDir, 'package.json'),
      JSON.stringify({ name: '@opencode-ai/plugin', type: 'module', main: 'index.js' }),
    )
    const { z } = await import('/home/penguin/.config/opencode/node_modules/zod/index.js')
    writeFileSync(
      join(shimDir, 'index.js'),
      `import { z } from ${JSON.stringify(pathToFileURL('/home/penguin/.config/opencode/node_modules/zod/index.js').href)};
export function tool(def) { return def; }
tool.schema = z;
`,
    )

    writeFileSync(
      join(temp, 'tsconfig.json'),
      JSON.stringify({
        compilerOptions: {
          target: 'ES2022',
          module: 'NodeNext',
          moduleResolution: 'NodeNext',
          rootDir: join(INTEGRATIONS_DIR, 'opencode-plugin'),
          outDir: distDir,
          strict: false,
          skipLibCheck: true,
          paths: {
            '@opencode-ai/plugin': [join(INTEGRATIONS_DIR, 'opencode-plugin/types/opencode-fallback.d.ts')],
            'node:*': [join(INTEGRATIONS_DIR, 'opencode-plugin/types/node-builtins.d.ts')],
          },
        },
        files: [join(INTEGRATIONS_DIR, 'opencode-plugin/agentic-assistant.ts')],
      }),
    )
    execFileSync('tsc', ['-p', join(temp, 'tsconfig.json')], { stdio: 'pipe' })
    writeFileSync(join(distDir, 'package.json'), '{"type":"module"}')

    const seenWsCalls = []
    const wssEdge = await createMockWssEdgeServer(temp, testJwt, (route, payload) => {
      seenWsCalls.push({ route, payload })
      if (route === 'action') {
        return {
          status: 200,
          data: {
            ok: true,
            summary: '2 tasks found',
            tasks: [{ id: 't1', title: 'Task 1', assigned_to: 'opencode' }],
          },
        }
      }
      if (payload.hook_event === 'UserPromptSubmit') {
        return {
          status: 200,
          data: {
            allow: true,
            injected_context: 'EA Recall: use WSS edge transport.',
            active_handoffs: [
              {
                id: 'h1',
                title: 'Finish OpenCode hooks',
                summary: 'Verify compaction anchor',
                from_pane_id: 'pane-1',
                next_steps: ['Run tests'],
              },
            ],
          },
        }
      }
      if (payload.hook_event === 'PreToolUse') {
        if (payload.active_file_path?.endsWith('/blocked.ts')) {
          return { status: 200, data: { allow: false, block_reason: 'Blocked file edit' } }
        }
        return {
          status: 200,
          data: {
            allow: true,
            peer_activities: [
              {
                pane_id: 'pane-9',
                active_file_path: payload.active_file_path,
                summary: 'Also editing file',
              },
            ],
          },
        }
      }
      if (payload.hook_event === 'PreCompact') {
        return {
          status: 200,
          data: {
            allow: true,
            state_anchor: 'Active branch release/v0.1.X',
            suggested_tasks: [{ id: 't1', title: 'OpenCode plugin', status: 'in_progress', assigned_to: 'opencode' }],
          },
        }
      }
      return { status: 200, data: { allow: true } }
    })

    const prevEdgeUrl = process.env.AA_EDGE_URL
    const prevEdgeCa = process.env.AA_EDGE_TLS_CA
    const prevEdgeJwt = process.env.AA_EDGE_JWT
    process.env.AA_EDGE_URL = wssEdge.endpoint
    process.env.AA_EDGE_TLS_CA = wssEdge.caPath
    process.env.AA_EDGE_JWT = testJwt

    try {
      const mod = await import(pathToFileURL(join(distDir, 'agentic-assistant.js')).href)
      const toasts = []
      const appLogs = []
      const hooks = await mod.default.server({
        client: {
          app: { log: async opts => appLogs.push(opts.body) },
          tui: { showToast: async opts => toasts.push(opts.body) },
        },
        directory: '/tmp/ws',
        worktree: '/tmp/ws',
      })

      await hooks.event({
        event: { type: 'session.created', properties: { info: { id: 'ses-1', directory: '/tmp/ws' } } },
      })
      await hooks['chat.message'](
        { sessionID: 'ses-1' },
        { parts: [{ type: 'text', text: 'check recall' }] },
      )

      const sys1 = { system: [] }
      await hooks['experimental.chat.system.transform']({ sessionID: 'ses-1' }, sys1)
      assert.equal(sys1.system.length, 1)
      assert.match(sys1.system[0], /EA Recall: use WSS edge transport/)
      assert.match(sys1.system[0], /Finish OpenCode hooks/)

      // Same unchanged recall must NOT duplicate on the next turn (delta injection).
      const sys2 = { system: [] }
      await hooks['experimental.chat.system.transform']({ sessionID: 'ses-1' }, sys2)
      assert.equal(sys2.system.length, 0)

      // MEMORY.md + peer collision warning emitted via toast + next system transform.
      await hooks['tool.execute.before'](
        { tool: 'write', sessionID: 'ses-1', callID: 'c1' },
        { args: { filePath: '/tmp/ws/MEMORY.md' } },
      )
      assert.ok(toasts.some(t => /MEMORY\.md/i.test(t.message)))
      assert.ok(toasts.some(t => /Cross-pane collision with pane-9/i.test(t.message)))

      const sys3 = { system: [] }
      await hooks['experimental.chat.system.transform']({ sessionID: 'ses-1' }, sys3)
      assert.equal(sys3.system.length, 1)
      assert.match(sys3.system[0], /Cross-pane collision with pane-9/)

      await assert.rejects(
        () =>
          hooks['tool.execute.before'](
            { tool: 'edit', sessionID: 'ses-1', callID: 'c2' },
            { args: { filePath: '/tmp/ws/blocked.ts' } },
          ),
        /Blocked file edit/,
      )

      await hooks['tool.execute.after'](
        { tool: 'edit', sessionID: 'ses-1', callID: 'c3', args: { filePath: '/tmp/ws/app.ts' } },
        { title: 'edit', output: 'updated', metadata: {} },
      )

      const compactOut = { context: [] }
      await hooks['experimental.session.compacting']({ sessionID: 'ses-1' }, compactOut)
      assert.equal(compactOut.context.length, 1)
      assert.match(compactOut.context[0], /<state_anchor/)
      assert.match(compactOut.context[0], /\/tmp\/ws\/app\.ts/)

      await hooks.event({ event: { type: 'session.compacted', properties: { sessionID: 'ses-1' } } })
      await hooks.event({ event: { type: 'session.idle', properties: { sessionID: 'ses-1' } } })

      const toolOut = await hooks.tool.assistant.execute(
        { resource: 'task', verb: 'list' },
        { sessionID: 'ses-1', messageID: 'm1', agent: 'build', directory: '/tmp/ws', worktree: '/tmp/ws', abort: new AbortController().signal },
      )
      assert.match(toolOut, /"ok": true/)
      assert.match(toolOut, /"assigned_to": "opencode"/)
      assert.equal(appLogs.length, 0)
      assert.ok(seenWsCalls.length >= 7)

      const fakeBin = makeTempDir('aa-bin-shim-')
      const shimPath = join(fakeBin, 'aia')
      const cliInvokedFile = join(temp, 'cli-invoked')
      writeFileSync(
        shimPath,
        `#!/bin/sh\ntouch ${JSON.stringify(cliInvokedFile)}\ncat >/dev/null\nprintf '{"allow":true,"injected_context":"CLI fallback recall"}\\n'\n`,
        { mode: 0o755 },
      )
      const prevPath = process.env.PATH
      process.env.PATH = `${fakeBin}:${prevPath ?? ''}`
      try {
        // Security invariant: HTTP 401 auth rejection must NEVER fall back to CLI shim.
        process.env.AA_EDGE_JWT = 'invalid-opencode-jwt'
        const unauthHook = await mod.dispatchHook('UserPromptSubmit', {
          session_id: 'ses-401',
          workspace_root: '/tmp/ws',
        })
        assert.equal(unauthHook.degraded, true)
        assert.match(String(unauthHook.error || ''), /401/)
        assert.equal(existsSync(cliInvokedFile), false, '401 must never trigger CLI fallback')
        await assert.rejects(
          () =>
            hooks.tool.assistant.execute(
              { resource: 'task', verb: 'list' },
              { sessionID: 'ses-1', messageID: 'm2', agent: 'build', directory: '/tmp/ws', worktree: '/tmp/ws', abort: new AbortController().signal },
            ),
          /401/,
        )
        assert.equal(existsSync(cliInvokedFile), false, '401 tool action must never trigger CLI fallback')

        // Verify fallback to `aia hook opencode <Event>` ONLY when WSS edge port is unreachable.
        process.env.AA_EDGE_JWT = testJwt
        const closedPort = await allocateClosedPort()
        process.env.AA_EDGE_URL = `wss://127.0.0.1:${closedPort}/v1/ws`
        const fbRes = await mod.dispatchHook('UserPromptSubmit', {
          session_id: 'ses-fb',
          workspace_root: '/tmp/ws',
        })
        assert.equal(fbRes.allow, true)
        assert.equal(fbRes.injected_context, 'CLI fallback recall')
        assert.equal(existsSync(cliInvokedFile), true)
      } finally {
        process.env.PATH = prevPath
      }
    } finally {
      if (prevEdgeUrl === undefined) delete process.env.AA_EDGE_URL
      else process.env.AA_EDGE_URL = prevEdgeUrl
      if (prevEdgeCa === undefined) delete process.env.AA_EDGE_TLS_CA
      else process.env.AA_EDGE_TLS_CA = prevEdgeCa
      if (prevEdgeJwt === undefined) delete process.env.AA_EDGE_JWT
      else process.env.AA_EDGE_JWT = prevEdgeJwt
      await wssEdge.close()
    }
  })
})

describe('claude mod runtime against Rust DTO envelopes', () => {
  it('fetches health, boards, tasks (assigned_to), handoffs, activities, notes envelopes and renders cleanly', async () => {
    const temp = makeTempDir('aa-claude-rt-')
    const distDir = join(temp, 'dist')

    const modShimDir = join(temp, 'node_modules/claude-code')
    execFileSync('mkdir', ['-p', modShimDir])
    writeFileSync(
      join(modShimDir, 'package.json'),
      JSON.stringify({ name: 'claude-code', type: 'module', main: 'index.js' }),
    )
    writeFileSync(
      join(modShimDir, 'index.js'),
      `export function atom(id, initial) { return { id, initial }; }
export async function read($, a) { return $.stateStore.has(a.id.key) ? $.stateStore.get(a.id.key) : a.initial; }
export async function update($, a, fn) { const next = fn(await read($, a)); $.stateStore.set(a.id.key, next); return next; }
`,
    )

    writeFileSync(
      join(temp, 'tsconfig.json'),
      JSON.stringify({
        compilerOptions: {
          target: 'ES2022',
          module: 'NodeNext',
          moduleResolution: 'NodeNext',
          rootDir: join(INTEGRATIONS_DIR, 'claude/mod'),
          outDir: distDir,
          strict: false,
          skipLibCheck: true,
          jsx: 'react',
          jsxFactory: 'h',
          jsxFragmentFactory: 'Fragment',
          paths: {
            'claude-code': [join(INTEGRATIONS_DIR, 'claude/mod/types/claude-code-fallback.d.ts')],
          },
        },
        files: [join(INTEGRATIONS_DIR, 'claude/mod/hooks/register.tsx')],
      }),
    )
    execFileSync('tsc', ['-p', join(temp, 'tsconfig.json')], { stdio: 'pipe' })
    writeFileSync(join(distDir, 'package.json'), '{"type":"module"}')

    const server = createServer((req, res) => {
      res.writeHead(200, { 'content-type': 'application/json' })
      if (req.url === '/api/v1/health') {
        res.end(JSON.stringify({ status: 'ok', ea_enabled: true, tpm_enabled: false }))
      } else if (req.url === '/api/v1/boards') {
        res.end(JSON.stringify({ boards: [{ id: 'b1', name: 'Main', repo: 'penguintechinc/agentic-assistant' }] }))
      } else if (req.url === '/api/v1/tasks') {
        const now = Date.now()
        const staleIso = new Date(now - 360_000).toISOString()
        res.end(
          JSON.stringify({
            done_retention_secs: 300,
            tasks: [
              { id: 't1', board_id: 'b1', title: 'Wire 5 harnesses', status: 'in_progress', assigned_to: 'claude', plan: 'Roll out hooks' },
              { id: 't2', board_id: 'b1', title: 'Document API routes', status: 'todo', assigned_to: 'agy' },
              { id: 't3', board_id: 'b1', title: 'Ship Done 5m lane', status: 'done', assigned_to: 'claude', expires_in_secs: 240 },
              { id: 't4', board_id: 'b1', title: 'Old expired task', status: 'done', assigned_to: 'claude', updated_at: staleIso },
            ],
          }),
        )
      } else if (req.url === '/api/v1/handoffs') {
        res.end(
          JSON.stringify({
            handoffs: [{ id: 'h1', title: 'Sync Codex trust', summary: 'Run aia hooks install', from_pane_id: 'pane-3' }],
          }),
        )
      } else if (req.url === '/api/v1/activities') {
        res.end(
          JSON.stringify({
            activities: [
              { id: 'a1', pane_id: 'pane-3', harness_kind: 3, activity_kind: 'edit', summary: 'Editing hooks.json' },
            ],
          }),
        )
      } else if (req.url === '/api/v1/tasks/t1/notes') {
        res.end(
          JSON.stringify({
            notes: [{ id: 'n1', task_id: 't1', author: 'agy', kind: 'handoff', content: 'DTO verified' }],
          }),
        )
      } else {
        res.writeHead(404).end(JSON.stringify({ error: 'not found' }))
      }
    })
    await new Promise(r => server.listen(0, '127.0.0.1', r))
    const baseUrl = `http://127.0.0.1:${server.address().port}`

    try {
      // Inject JSX runtime globals used by classic h/Fragment compile.
      globalThis.h = (tag, props, ...children) => ({ tag, props: props || {}, children })
      globalThis.Fragment = ({ children }) => ({ tag: 'Fragment', props: {}, children })

      const mod = await import(pathToFileURL(join(distDir, 'hooks/register.js')).href)
      assert.equal(mod.sanitize('\x1b[31mhello\x1b[0m\nworld'), 'hello world')

      const registeredHooks = []
      const on = (...args) => {
        const handler = args[args.length - 1]
        registeredHooks.push({ pattern: args[0], matcher: args.length === 3 ? args[1] : null, handler })
      }
      mod.register(on, {})

      const fakeEngine = {
        stateStore: new Map(),
        env: {
          get: async name => (name === 'AGENTIC_ASSISTANT_URL' ? baseUrl : undefined),
          set: async () => ({}),
        },
        http: {
          fetch: async (url, init) => {
            const resp = await fetch(url, { method: init?.method || 'GET' })
            const text = await resp.text()
            return { status: resp.status, ok: resp.ok, headers: {}, text }
          },
        },
        clock: {
          now: async () => Date.now(),
          sleep: async () => {},
          after: () => ({ cancel() {} }),
          every: () => ({ cancel() {} }),
        },
        command: { register: async () => {} },
        ui: {
          open: async () => ({ isPlaced: true }),
          resolve: () => ({
            Box: props => ({ type: 'Box', props }),
            Text: props => ({ type: 'Text', props }),
          }),
        },
      }

      const cmdHook = registeredHooks.find(r => r.pattern === 'command.run')
      const cmdResult = await cmdHook.handler(fakeEngine, {})
      assert.match(cmdResult.text, /EA:on TPM:off/)
      assert.match(cmdResult.text, /4 tasks, 1 panes, 1 handoffs/)

      const renderHook = registeredHooks.find(r => r.pattern === 'ui.render')
      const tree = await renderHook.handler(fakeEngine, {
        component: 'Pane',
        requestId: 'agentic-assistant-panel',
        viewport: { rows: 36, columns: 100 },
      })
      const serialized = JSON.stringify(tree)
      assert.match(serialized, /EA:.*ON.*TPM:.*OFF/)
      assert.match(serialized, /Todo \(1\)/)
      assert.match(serialized, /In Progress \(1\)/)
      assert.match(serialized, /Review \(0\)/)
      assert.match(serialized, /Done \(5m\) \(1\)/)
      assert.match(serialized, /Wire 5 harnesses/)
      assert.match(serialized, /Document API routes/)
      assert.match(serialized, /✓ Ship Done 5m lane \(4m left\)/)
      assert.doesNotMatch(serialized, /Old expired task/)
      assert.doesNotMatch(serialized, /"width":"50%"/)
      assert.match(serialized, /\[claude\]/)
      assert.match(serialized, /Sync Codex trust/)
      assert.match(serialized, /Editing hooks\.json/)
      assert.match(serialized, /DTO verified/)

      // Verify explicit offline state when server shuts down.
      await new Promise(r => server.close(r))
      const offlineResult = await cmdHook.handler(fakeEngine, {})
      assert.match(offlineResult.text, /offline at/)
    } finally {
      delete globalThis.h
      delete globalThis.Fragment
      if (server.listening) {
        await new Promise(r => server.close(r))
      }
    }
  })
})
