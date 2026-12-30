import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { describe, it } from 'node:test'
import activate, {
  deactivate,
  matchActiveBoard,
  matchWorkspaceEntry,
  parseGitRemoteSlug,
  resolveGitRepoIdentity,
  scopeItemsToBoard,
  selectActiveBoardId,
  selectBoardIdByBranch,
  type BoardItem,
  type NormalizedOrcaWorkspace,
  type PanelSnapshot,
  type TaskItem,
} from '../src/worker.ts'
import type { JsonValue, OrcaWorkerApi } from 'orca/worker'

const SAMPLE_BOARDS: BoardItem[] = [
  {
    id: 'board-waddles',
    name: 'waddles',
    workspace_path: '/home/penguin/code/waddles',
    repo: 'penguintechinc/waddles',
  },
  {
    id: 'board-experiments',
    name: 'experiments',
    workspace_path: '/home/penguin/code/experiments',
    repo: 'penguintechinc/experiments',
  },
  {
    id: 'board-skauswatch',
    name: 'skauswatch',
    workspace_path: '/home/penguin/code/skauswatch',
    repo: 'penguintechinc/skauswatch',
  },
  {
    id: 'board-aiassistant',
    name: 'agentic-assistant',
    workspace_path: '/home/penguin/code/experiments/aiassistant',
    repo: 'penguintechinc/agentic-assistant',
  },
]

describe('parseGitRemoteSlug', () => {
  it('parses SSH git remote URLs', () => {
    assert.deepEqual(parseGitRemoteSlug('git@github.com:penguintechinc/experiments.git'), {
      owner: 'penguintechinc',
      repo: 'experiments',
      slug: 'penguintechinc/experiments',
    })
  })

  it('parses HTTPS git remote URLs', () => {
    assert.deepEqual(parseGitRemoteSlug('https://github.com/penguintechinc/experiments.git'), {
      owner: 'penguintechinc',
      repo: 'experiments',
      slug: 'penguintechinc/experiments',
    })
  })

  it('strips embedded credentials, query strings, and fragments', () => {
    assert.deepEqual(
      parseGitRemoteSlug(
        'https://user:secret@github.com/penguintechinc/experiments.git?ref=main#top',
      ),
      {
        owner: 'penguintechinc',
        repo: 'experiments',
        slug: 'penguintechinc/experiments',
      },
    )
  })

  it('returns null for empty or invalid remote URLs', () => {
    assert.equal(parseGitRemoteSlug(''), null)
    assert.equal(parseGitRemoteSlug('not-a-remote'), null)
    assert.equal(parseGitRemoteSlug('https://github.com/only-owner'), null)
  })
})

describe('resolveGitRepoIdentity', () => {
  it('resolves a normal git repo, in-tree linked worktree, and external linked worktree', () => {
    const base = mkdtempSync(join(tmpdir(), 'orca-board-test-'))
    try {
      const repoRoot = join(base, 'experiments')
      const dotGit = join(repoRoot, '.git')
      const wtMetaInTree = join(dotGit, 'worktrees', 'feature-edge-wss-jwt')
      const wtInTree = join(repoRoot, '.worktrees', 'feature-edge-wss-jwt')
      const wtMetaExternal = join(dotGit, 'worktrees', 'orca-ext-wt')
      const wtExternal = join(base, 'external-worktree')

      mkdirSync(wtMetaInTree, { recursive: true })
      mkdirSync(wtInTree, { recursive: true })
      mkdirSync(wtMetaExternal, { recursive: true })
      mkdirSync(wtExternal, { recursive: true })

      writeFileSync(
        join(dotGit, 'config'),
        '[core]\n\trepositoryformatversion = 0\n[remote "origin"]\n\turl = git@github.com:penguintechinc/experiments.git\n',
        'utf8',
      )
      writeFileSync(join(wtMetaInTree, 'commondir'), '../..\n', 'utf8')
      writeFileSync(join(wtInTree, '.git'), `gitdir: ${wtMetaInTree}\n`, 'utf8')
      writeFileSync(join(wtMetaExternal, 'commondir'), '../..\n', 'utf8')
      writeFileSync(join(wtExternal, '.git'), `gitdir: ${wtMetaExternal}\n`, 'utf8')

      const mainId = resolveGitRepoIdentity(repoRoot)
      assert.deepEqual(mainId, {
        canonicalRepoRoot: repoRoot,
        worktreePath: repoRoot,
        repoSlug: 'penguintechinc/experiments',
        repoName: 'experiments',
      })

      const inTreeId = resolveGitRepoIdentity(wtInTree)
      assert.deepEqual(inTreeId, {
        canonicalRepoRoot: repoRoot,
        worktreePath: wtInTree,
        repoSlug: 'penguintechinc/experiments',
        repoName: 'experiments',
      })

      const extId = resolveGitRepoIdentity(wtExternal)
      assert.deepEqual(extId, {
        canonicalRepoRoot: repoRoot,
        worktreePath: wtExternal,
        repoSlug: 'penguintechinc/experiments',
        repoName: 'experiments',
      })
    } finally {
      rmSync(base, { recursive: true, force: true })
    }
  })

  it('falls back structurally for non-existent remote/SSH worktree paths', () => {
    const remotePath = '/remote/code/experiments/.worktrees/feature-edge-wss-jwt'
    assert.deepEqual(resolveGitRepoIdentity(remotePath), {
      canonicalRepoRoot: '/remote/code/experiments',
      worktreePath: remotePath,
      repoSlug: null,
      repoName: 'experiments',
    })
  })
})

describe('matchWorkspaceEntry', () => {
  const workspaces: NormalizedOrcaWorkspace[] = [
    {
      id: 'ws-exp',
      projectId: 'proj-exp',
      path: '/home/penguin/code/experiments/.worktrees/feature-edge-wss-jwt',
      repoPath: '/home/penguin/code/experiments',
      projectPath: null,
      repoName: 'experiments',
      projectName: 'experiments',
      branch: 'feature/edge-wss-jwt',
      displayName: 'Renamed Chat Tab',
      terminalIds: ['term-exp-1', 'term-shared'],
    },
    {
      id: 'ws-waddles-main',
      projectId: 'proj-waddles',
      path: '/home/penguin/code/waddles',
      repoPath: '/home/penguin/code/waddles',
      projectPath: null,
      repoName: 'waddles',
      projectName: 'waddles',
      branch: 'main',
      displayName: 'main',
      terminalIds: ['term-wad-1'],
    },
    {
      id: 'ws-skaus-main',
      projectId: 'proj-skaus',
      path: '/home/penguin/code/skauswatch',
      repoPath: '/home/penguin/code/skauswatch',
      projectPath: null,
      repoName: 'skauswatch',
      projectName: 'skauswatch',
      branch: 'main',
      displayName: 'main',
      terminalIds: ['term-skaus-1'],
    },
  ]

  it('matches by workspaceId, path, terminalIds, (displayName, branch), and unique branch', () => {
    assert.equal(matchWorkspaceEntry(workspaces, { workspaceId: 'ws-exp' })?.id, 'ws-exp')
    assert.equal(
      matchWorkspaceEntry(workspaces, {
        workspacePath: '/home/penguin/code/waddles/',
      })?.id,
      'ws-waddles-main',
    )
    assert.equal(
      matchWorkspaceEntry(workspaces, { terminalIds: ['term-skaus-1'] })?.id,
      'ws-skaus-main',
    )
    assert.equal(
      matchWorkspaceEntry(workspaces, {
        displayName: 'Renamed Chat Tab',
        branch: 'feature/edge-wss-jwt',
      })?.id,
      'ws-exp',
    )
    assert.equal(
      matchWorkspaceEntry(workspaces, {
        displayName: 'Completely Different Label',
        branch: 'feature/edge-wss-jwt',
      })?.id,
      'ws-exp',
    )
  })

  it('breaks ambiguous main branch ties with hookHint.workspaceId', () => {
    const matched = matchWorkspaceEntry(
      workspaces,
      { displayName: 'main', branch: 'main' },
      { workspaceId: 'ws-skaus-main' },
    )
    assert.equal(matched?.id, 'ws-skaus-main')
  })

  it('falls back to hookHint.workspaceId when readContext is empty', () => {
    const matched = matchWorkspaceEntry(workspaces, {}, { workspaceId: 'ws-exp' })
    assert.equal(matched?.id, 'ws-exp')
  })

  it('never lets a background hook override a matched focused workspace', () => {
    const matched = matchWorkspaceEntry(
      workspaces,
      { workspaceId: 'ws-exp', displayName: 'Renamed Chat Tab', branch: 'feature/edge-wss-jwt' },
      { workspaceId: 'ws-waddles-main', terminalId: 'term-wad-1' },
    )
    assert.equal(matched?.id, 'ws-exp')
  })
})

describe('matchActiveBoard and selectActiveBoardId', () => {
  it('matches linked worktrees to parent repo board instead of the first board', () => {
    const result = matchActiveBoard(SAMPLE_BOARDS, {
      workspacePath: '/home/penguin/code/experiments/.worktrees/feature-edge-wss-jwt',
      canonicalRepoRoot: '/home/penguin/code/experiments',
      displayName: 'feature-edge-wss-jwt',
      branch: 'feature/edge-wss-jwt',
    })
    assert.deepEqual(result, { boardId: 'board-experiments', matched: true })
  })

  it('prefers a dedicated subfolder workspace board over its parent repo board', () => {
    const result = matchActiveBoard(SAMPLE_BOARDS, {
      workspacePath: '/home/penguin/code/experiments/aiassistant',
      canonicalRepoRoot: '/home/penguin/code/experiments',
      displayName: 'aiassistant',
    })
    assert.deepEqual(result, { boardId: 'board-aiassistant', matched: true })
  })

  it('matches via repoSlug when local container path differs', () => {
    const result = matchActiveBoard(SAMPLE_BOARDS, {
      workspacePath: '/workspace/project',
      repoSlug: 'penguintechinc/experiments',
      displayName: 'project',
    })
    assert.deepEqual(result, { boardId: 'board-experiments', matched: true })
  })

  it('matches via projectName and delimited displayName tokens', () => {
    assert.equal(
      selectActiveBoardId(SAMPLE_BOARDS, { projectName: 'skauswatch', displayName: 'main' }),
      'board-skauswatch',
    )
    assert.equal(
      selectActiveBoardId(SAMPLE_BOARDS, 'experiments · feature-edge-wss-jwt'),
      'board-experiments',
    )
  })

  it('selects board by non-generic branch and ignores generic main', () => {
    const tasks: TaskItem[] = [
      {
        id: 't-main',
        board_id: 'board-waddles',
        title: 'Main task',
        status: 'todo',
        branch: 'main',
      },
      {
        id: 't-exp',
        board_id: 'board-experiments',
        title: 'Edge WSS JWT',
        status: 'in_progress',
        branch: 'feature/edge-wss-jwt',
        updated_at: '2026-12-18T10:00:00Z',
      },
    ]
    assert.equal(selectBoardIdByBranch(SAMPLE_BOARDS, tasks, 'feature/edge-wss-jwt'), 'board-experiments')
    assert.equal(selectBoardIdByBranch(SAMPLE_BOARDS, tasks, 'main'), null)
  })
})

describe('activate + getSnapshot end-to-end board switching', () => {
  it('auto-selects experiments on open, honors same-workspace pin, and unpins with fresh tasks on switch', async () => {
    const prevFetch = globalThis.fetch
    const prevEdgeUrl = process.env.AA_EDGE_URL
    const prevEdgeJwt = process.env.AA_EDGE_JWT
    process.env.AA_EDGE_URL = 'wss://127.0.0.1:1/v1/ws'
    process.env.AA_EDGE_JWT = 'test-token'

    let currentWorkspace = {
      id: 'ws-exp',
      projectId: 'proj-exp',
      displayName: 'feature-edge-wss-jwt',
      branch: 'feature/edge-wss-jwt',
      path: '/home/penguin/code/experiments/.worktrees/feature-edge-wss-jwt',
      terminals: [{ id: 'term-exp' }],
    }

    const tasksByBoard: Record<string, TaskItem[]> = {
      'board-waddles': [
        { id: 'task-wad-1', board_id: 'board-waddles', title: 'Waddles task', status: 'todo' },
      ],
      'board-experiments': [
        { id: 'task-exp-1', board_id: 'board-experiments', title: 'Experiments task', status: 'in_progress' },
      ],
      'board-skauswatch': [
        { id: 'task-skaus-1', board_id: 'board-skauswatch', title: 'Skauswatch task', status: 'todo' },
      ],
    }

    const fetchedTaskUrls: string[] = []
    globalThis.fetch = (async (input: string | URL | Request) => {
      const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
      const parsed = new URL(urlStr)
      if (parsed.pathname === '/api/v1/health') {
        return new Response(JSON.stringify({ status: 'ok', ea_enabled: true, tpm_enabled: true }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      if (parsed.pathname === '/api/v1/boards') {
        return new Response(JSON.stringify({ boards: SAMPLE_BOARDS }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      if (parsed.pathname === '/api/v1/tasks') {
        fetchedTaskUrls.push(parsed.pathname + parsed.search)
        const bid = parsed.searchParams.get('board_id')
        const list = bid
          ? (tasksByBoard[bid] ?? [])
          : Object.values(tasksByBoard).flat()
        return new Response(JSON.stringify({ tasks: list, done_retention_secs: 300 }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      if (parsed.pathname === '/api/v1/handoffs') {
        return new Response(JSON.stringify({ handoffs: [] }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      if (parsed.pathname === '/api/v1/activities') {
        return new Response(JSON.stringify({ activities: [] }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      return new Response('not found', { status: 404 })
    }) as typeof fetch

    const panelHandlers = new Map<string, (input: JsonValue | undefined, context: unknown) => unknown>()
    const mockOrca = {
      commands: {
        register: () => ({ dispose() {} }),
      },
      hooks: {
        on: () => ({ dispose() {} }),
      },
      host: {
        has: (method: string) =>
          method === 'workspace.readContext' ||
          method === 'workspace.list' ||
          method === 'project.list' ||
          method === 'statusBar.update',
        call: async (method: string) => {
          if (method === 'workspace.readContext') {
            return {
              workspaceId: currentWorkspace.id,
              projectId: currentWorkspace.projectId,
              branch: currentWorkspace.branch,
              displayName: currentWorkspace.displayName,
              terminals: currentWorkspace.terminals,
            }
          }
          if (method === 'workspace.list') {
            return {
              workspaces: [
                {
                  id: 'ws-exp',
                  projectId: 'proj-exp',
                  path: '/home/penguin/code/experiments/.worktrees/feature-edge-wss-jwt',
                  branch: 'feature/edge-wss-jwt',
                  displayName: 'feature-edge-wss-jwt',
                  terminals: [{ id: 'term-exp' }],
                },
                {
                  id: 'ws-skaus',
                  projectId: 'proj-skaus',
                  path: '/home/penguin/code/skauswatch',
                  branch: 'main',
                  displayName: 'main',
                  terminals: [{ id: 'term-skaus' }],
                },
              ],
            }
          }
          if (method === 'project.list') {
            return {
              projects: [
                { id: 'proj-exp', name: 'experiments', path: '/home/penguin/code/experiments' },
                { id: 'proj-skaus', name: 'skauswatch', path: '/home/penguin/code/skauswatch' },
              ],
            }
          }
          if (method === 'statusBar.update') {
            return { ok: true as const }
          }
          return null
        },
      },
      panels: {
        handle: (name: string, handler: (input: JsonValue | undefined, context: unknown) => unknown) => {
          panelHandlers.set(name, handler)
          return { dispose() {} }
        },
        post: () => {},
      },
      settings: {
        get: async () => ({ url: 'http://127.0.0.1:3847', autoStart: false }),
      },
      log: () => {},
    } as unknown as OrcaWorkerApi

    try {
      activate(mockOrca)
      const getSnapshot = panelHandlers.get('getSnapshot')
      assert.ok(getSnapshot, 'getSnapshot handler must be registered')

      // 1. Opening worktree in experiments selects experiments and fetches only its tasks.
      const snap1 = (await getSnapshot(undefined, {})) as PanelSnapshot
      assert.equal(snap1.activeBoardId, 'board-experiments')
      assert.equal(snap1.boardPinned, false)
      assert.deepEqual(
        snap1.tasks.map(t => t.id),
        ['task-exp-1'],
      )
      assert.equal(fetchedTaskUrls.at(-1), '/api/v1/tasks?board_id=board-experiments')

      // 2. Manually pinning waddles stays on waddles while in the same workspace.
      const snap2 = (await getSnapshot({ boardId: 'board-waddles' }, {})) as PanelSnapshot
      assert.equal(snap2.activeBoardId, 'board-waddles')
      assert.equal(snap2.boardPinned, true)
      assert.deepEqual(
        snap2.tasks.map(t => t.id),
        ['task-wad-1'],
      )

      const snap3 = (await getSnapshot(undefined, {})) as PanelSnapshot
      assert.equal(snap3.activeBoardId, 'board-waddles')
      assert.equal(snap3.boardPinned, true)

      // 3. Switching workspace to skauswatch clears the pin and returns skauswatch's board AND tasks immediately.
      currentWorkspace = {
        id: 'ws-skaus',
        projectId: 'proj-skaus',
        displayName: 'main',
        branch: 'main',
        path: '/home/penguin/code/skauswatch',
        terminals: [{ id: 'term-skaus' }],
      }
      const snap4 = (await getSnapshot(undefined, {})) as PanelSnapshot
      assert.equal(snap4.activeBoardId, 'board-skauswatch')
      assert.equal(snap4.boardPinned, false)
      assert.deepEqual(
        snap4.tasks.map(t => t.id),
        ['task-skaus-1'],
      )
      assert.equal(fetchedTaskUrls.at(-1), '/api/v1/tasks?board_id=board-skauswatch')
    } finally {
      deactivate()
      globalThis.fetch = prevFetch
      if (prevEdgeUrl === undefined) {
        delete process.env.AA_EDGE_URL
      } else {
        process.env.AA_EDGE_URL = prevEdgeUrl
      }
      if (prevEdgeJwt === undefined) {
        delete process.env.AA_EDGE_JWT
      } else {
        process.env.AA_EDGE_JWT = prevEdgeJwt
      }
    }
  })
})

describe('scopeItemsToBoard', () => {
  const taskOn = (id: string, boardId: string | null): TaskItem =>
    ({ id, board_id: boardId, status: 'todo', title: id, assigned_to: 'claude' }) as unknown as TaskItem
  const handoffFor = (id: string, taskIds: string[]) =>
    ({ id, task_ids: taskIds }) as unknown as import('../src/worker.ts').HandoffItem
  const activityFor = (id: string, workspaceId: string | null | undefined) =>
    ({ id, workspace_id: workspaceId }) as unknown as import('../src/worker.ts').ActivityItem

  it('keeps only tasks on the active board, with linked handoffs and workspace-matched activities', () => {
    const out = scopeItemsToBoard({
      tasks: [taskOn('t1', 'b1'), taskOn('t2', 'b2')],
      handoffs: [handoffFor('h1', ['t1']), handoffFor('h2', ['t2'])],
      activities: [activityFor('a1', '/repo/a'), activityFor('a2', '/repo/b')],
      activeBoardId: 'b1',
      workspacePath: '/repo/a',
    })
    assert.deepEqual(out.tasks.map(t => t.id), ['t1'])
    assert.deepEqual(out.handoffs.map(h => h.id), ['h1'])
    assert.deepEqual(out.activities.map(a => a.id), ['a1'])
  })

  it('returns empty lists when no board is active', () => {
    const out = scopeItemsToBoard({
      tasks: [taskOn('t1', 'b1'), taskOn('t2', null)],
      handoffs: [handoffFor('h1', ['t1'])],
      activities: [activityFor('a1', '/repo/a')],
      activeBoardId: null,
      workspacePath: '/repo/a',
    })
    assert.deepEqual(out, { tasks: [], handoffs: [], activities: [] })
  })

  it('hides unlabelled tasks, handoffs on them, and unlabelled activities', () => {
    const out = scopeItemsToBoard({
      tasks: [taskOn('t1', null), taskOn('t2', undefined as unknown as null)],
      handoffs: [handoffFor('h1', ['t1'])],
      activities: [activityFor('a1', null), activityFor('a2', '   '), activityFor('a3', undefined)],
      activeBoardId: 'b1',
      workspacePath: '/repo/a',
    })
    assert.deepEqual(out.tasks, [])
    assert.deepEqual(out.handoffs, [])
    assert.deepEqual(out.activities, [])
  })

  it('hides tasks, handoffs, and activities belonging to another board or workspace', () => {
    const out = scopeItemsToBoard({
      tasks: [taskOn('t-other', 'b2')],
      handoffs: [handoffFor('h-other', ['t-other'])],
      activities: [activityFor('a-other', '/repo/b')],
      activeBoardId: 'b1',
      workspacePath: '/repo/a',
    })
    assert.deepEqual(out.tasks, [])
    assert.deepEqual(out.handoffs, [])
    assert.deepEqual(out.activities, [])
  })

  it('hides activities when no workspace path is known', () => {
    const out = scopeItemsToBoard({
      tasks: [taskOn('t1', 'b1')],
      handoffs: [],
      activities: [activityFor('a1', '/repo/a')],
      activeBoardId: 'b1',
      workspacePath: null,
    })
    assert.deepEqual(out.activities, [])
    assert.deepEqual(out.tasks.map(t => t.id), ['t1'])
  })
})
