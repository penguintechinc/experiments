import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { importTodoPlan, listBoards, listTasks } from './api';
import { App } from './App';
import type {
  Board,
  DocWatch,
  Handoff,
  MemoryEdge,
  MemoryRecord,
  ModesStatus,
  Note,
  PaneActivity,
  RuleProposal,
  RuleRecord,
  SkillPackage,
  Task,
} from './types';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

const mockModes: ModesStatus = {
  modes: { ea: true, tpm: true },
  auth_mode: 'oidc',
  tenant: 'penguintech',
  team: 'platform',
};

const mockBoard: Board = {
  id: 'board-1',
  name: 'Agentic Assistant Core',
  repo: 'penguintechinc/agentic-assistant',
  gh_org: 'penguintechinc',
  gh_project_number: 7,
  created_at: '2026-12-09T10:00:00Z',
  updated_at: '2026-12-09T10:00:00Z',
};

const mockTasks: Task[] = [
  {
    id: 'task-1',
    board_id: 'board-1',
    title: 'Wire Axum WebSocket live broadcaster',
    description: 'Broadcast AssistantEvent frames to /ws bridge clients.',
    plan: '1. Subscribe to broadcast\n2. Forward JSON events',
    status: 'todo',
    priority: 'high',
    assigned_to: 'claude',
    branch: 'feature/ws-bridge',
    touched_paths: ['server/webui/src/api.ts', 'crates/server/src/ws.rs'],
    gh_issue_number: 42,
    created_at: '2026-12-09T10:15:00Z',
    updated_at: '2026-12-09T10:15:00Z',
  },
  {
    id: 'task-2',
    board_id: 'board-1',
    title: 'Implement OpenCode hook adapter',
    description: 'Normalize stdin hook JSON into HandleHookRequest.',
    plan: 'Parse payload and invoke gRPC.',
    status: 'in_progress',
    priority: 'critical',
    assigned_to: 'opencode',
    branch: 'feature/opencode-hook',
    touched_paths: ['wrapper/src/opencode.rs'],
    created_at: '2026-12-09T11:00:00Z',
    updated_at: '2026-12-09T11:00:00Z',
  },
  {
    id: 'task-3',
    board_id: 'board-1',
    title: 'Verify Orca panel iframe bridge',
    description: 'Ensure loop-back panel connects cleanly.',
    plan: 'Check panel handshake',
    status: 'review',
    priority: 'medium',
    assigned_to: 'orca',
    branch: null,
    touched_paths: ['integrations/orca-plugin/src/worker.ts'],
    created_at: '2026-12-09T11:30:00Z',
    updated_at: '2026-12-09T11:30:00Z',
  },
];

const mockNotes: Note[] = [
  {
    id: 'note-1',
    task_id: 'task-1',
    author: 'agy',
    kind: 'handoff',
    content: 'Broadcast channel wired, needs frontend reconnect verification.',
    created_at: '2026-12-09T12:00:00Z',
  },
];

const mockPanes: PaneActivity[] = [
  {
    id: 'act-1',
    pane_id: 'pane-1',
    session_id: 'sess-claude',
    harness: 'claude',
    activity_kind: 'post_tool_use',
    summary: 'Editing WebUI API client envelopes',
    active_file_path: 'server/webui/src/api.ts',
    tool_name: 'Edit',
    git_branch: 'release/v0.1.X',
    touched_paths: ['server/webui/src/api.ts', 'server/webui/src/types.ts'],
    occurred_at: '2026-12-09T12:10:00Z',
  },
  {
    id: 'act-2',
    pane_id: 'pane-2',
    session_id: 'sess-codex',
    harness: 'codex',
    activity_kind: 'pre_tool_use',
    summary: 'Running cargo deny check',
    active_file_path: 'deny.toml',
    tool_name: 'Bash',
    git_branch: 'release/v0.1.X',
    touched_paths: ['deny.toml'],
    occurred_at: '2026-12-09T12:11:00Z',
  },
  {
    id: 'act-3',
    pane_id: 'pane-3',
    session_id: 'sess-agy',
    harness_kind: 2,
    activity_kind: 'post_tool_use',
    summary: 'Reviewing protocol proto contracts',
    active_file_path: 'proto/assistant/v1/assistant.proto',
    tool_name: 'Read',
    git_branch: 'release/v0.1.X',
    occurred_at: '2026-12-09T12:12:00Z',
  },
];

const mockHandoffs: Handoff[] = [
  {
    id: 'handoff-1',
    from_harness: 'claude',
    to_harness: 'codex',
    from_pane_id: 'pane-1',
    to_pane_id: 'pane-2',
    status: 'pending',
    title: 'Verify WebUI DTO envelopes',
    summary: 'All API endpoints unwrap Rust server DTO objects cleanly.',
    open_files: ['server/webui/src/api.ts'],
    next_steps: ['Run npm test -- --run'],
    blocker_notes: [],
    created_at: '2026-12-09T12:05:00Z',
  },
];

const mockMemories: MemoryRecord[] = [
  {
    id: 'mem-1',
    scope: 'user',
    kind: 'preference',
    title: 'Use rustls with aws-lc-rs only',
    content: 'Never introduce openssl-sys or ring dependencies into Rust crates.',
    tags: ['tls', 'security'],
    file_refs: ['deny.toml'],
    recall_count: 9,
    relevance_score: 0.96,
    created_at: '2026-12-09T09:00:00Z',
  },
  {
    id: 'mem-2',
    scope: 'tenant',
    kind: 'fact',
    title: 'aa-server HTTP bridge binds 127.0.0.1:3847',
    content: 'Loopback-only HTTP + WebSocket bridge serves React WebUI and Orca iframe.',
    tags: ['architecture', 'bridge'],
    file_refs: ['docs/ARCHITECTURE.md'],
    recall_count: 4,
    relevance_score: 0.91,
    created_at: '2026-12-09T09:30:00Z',
  },
];

const mockEdges: MemoryEdge[] = [
  {
    id: 'edge-1',
    source: 'aa-server',
    relation: 'enforces_rls_via',
    target: 'aa_app',
    scope: 'tenant',
    confidence: 0.98,
  },
];

const mockLessons: MemoryRecord[] = [
  {
    id: 'lesson-1',
    scope: 'team',
    kind: 'worked_well',
    title: 'Envelope-strict REST parsing catches schema drift early',
    content: 'Validating {"boards":[...]} envelopes prevents runtime boards.find crashes.',
    tags: ['webui', 'dto'],
    file_refs: ['server/webui/src/api.ts'],
    recall_count: 6,
    created_at: '2026-12-09T10:00:00Z',
  },
  {
    id: 'lesson-2',
    scope: 'team',
    kind: 'anti_pattern',
    title: 'Never mock unwrapped arrays in frontend tests',
    content: 'Mocks must always mirror Rust DTO envelope objects.',
    tags: ['testing'],
    file_refs: ['server/webui/src/App.test.tsx'],
    recall_count: 5,
    created_at: '2026-12-09T10:20:00Z',
  },
];

const mockRules: RuleRecord[] = [
  {
    id: 'rule-1',
    code: 'SEC-TLS-RUSTLS',
    title: 'Require rustls with aws-lc-rs',
    description: 'Disallow openssl-sys and native-tls in Cargo.toml.',
    pattern_glob: '**/Cargo.toml',
    match_expression: 'openssl-sys|native-tls',
    severity: 'error',
    scope: 'tenant',
    blocking: true,
    updated_at: '2026-12-09T08:00:00Z',
  },
];

const mockDocWatches: DocWatch[] = [
  {
    id: 'watch-1',
    title: 'Architecture Bridge Contract',
    doc_path: 'docs/ARCHITECTURE.md',
    watched_code_globs: ['proto/**/*.proto', 'server/webui/src/api.ts'],
    expected_section: 'Two-Plane Protocol',
    severity: 'warning',
    is_stale: true,
    last_verified: '2026-12-09T07:00:00Z',
  },
  {
    id: 'watch-2',
    title: 'Testing Guide Parity',
    doc_path: 'docs/TESTING.md',
    watched_code_globs: ['Makefile'],
    expected_section: 'Test Suites',
    severity: 'info',
    is_stale: false,
    last_verified: '2026-12-09T11:50:00Z',
  },
];

const mockPackages: SkillPackage[] = [
  {
    id: 'pkg-1',
    slug: 'rust-dto-envelopes',
    name: 'Rust DTO Envelope Discipline',
    version: '0.1.0',
    summary: 'Always unwrap Rust JSON object envelopes in WebUI clients.',
    instructions_markdown:
      '# Rust DTO Envelopes\n\n- Parse `{ boards }` and `{ tasks }` envelopes.\n- Fail loudly on unwrapped arrays.',
    scope: 'team',
    package_status: 1,
    trigger_globs: ['server/webui/src/**/*.ts'],
    source_memory_ids: ['mem-1', 'lesson-1'],
    created_at: '2026-12-09T11:00:00Z',
  },
];

const mockProposals: RuleProposal[] = [
  {
    id: 'prop-1',
    title: 'Forbid silent catch fallbacks in API clients',
    rationale: 'Three debugging sessions traced silent failures to empty catch blocks.',
    proposed_rule_code: 'UI-NO-SILENT-CATCH',
    proposed_pattern_glob: 'server/webui/src/**/*.ts*',
    proposed_match_expression: '\\.catch\\(\\(\\) => \\[\\]\\)',
    severity: 'warning',
    proposal_status: 1,
    confidence: 0.92,
    created_at: '2026-12-09T11:10:00Z',
  },
];

function createDefaultFetchMock() {
  return vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = (init?.method ?? 'GET').toUpperCase();

    if (url.endsWith('/api/v1/health')) {
      return jsonResponse({ status: 'ok', version: '0.1.0' });
    }
    if (url.endsWith('/api/v1/modes') && method === 'GET') {
      return jsonResponse(mockModes);
    }
    if (url.endsWith('/api/v1/modes') && method === 'PATCH') {
      const body = JSON.parse(String(init?.body ?? '{}')) as { ea?: boolean; tpm?: boolean };
      return jsonResponse({
        ...mockModes,
        modes: {
          ea: body.ea ?? mockModes.modes.ea,
          tpm: body.tpm ?? mockModes.modes.tpm,
        },
      });
    }
    if (url.endsWith('/api/v1/panes')) {
      return jsonResponse({ activities: mockPanes });
    }
    if (url.endsWith('/api/v1/boards') && method === 'GET') {
      return jsonResponse({ boards: [mockBoard] });
    }
    if (url.includes('/api/v1/tasks/task-1/notes') && method === 'GET') {
      return jsonResponse({ notes: mockNotes });
    }
    if (url.includes('/api/v1/tasks') && method === 'GET') {
      return jsonResponse({ tasks: mockTasks });
    }
    if (url.endsWith('/api/v1/handoffs') && method === 'GET') {
      return jsonResponse({ handoffs: mockHandoffs });
    }
    if (url.includes('/api/v1/memories') && method === 'GET') {
      const parsed = new URL(url, 'http://localhost');
      const q = (parsed.searchParams.get('q') ?? '').toLowerCase();
      const filtered = q
        ? mockMemories.filter(
            (m) =>
              m.title.toLowerCase().includes(q) || m.content.toLowerCase().includes(q)
          )
        : mockMemories;
      return jsonResponse({ memories: filtered, edges: mockEdges });
    }
    if (url.includes('/api/v1/lessons') && method === 'GET') {
      return jsonResponse({ lessons: mockLessons });
    }
    if (url.endsWith('/api/v1/rules') && method === 'GET') {
      return jsonResponse({ rules: mockRules, doc_watches: mockDocWatches });
    }
    if (url.endsWith('/api/v1/skills') && method === 'GET') {
      return jsonResponse({ packages: mockPackages, proposals: mockProposals });
    }

    return jsonResponse({ error: `Unhandled route: ${method} ${url}` }, 404);
  });
}

describe('Agentic Assistant WebUI', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('rejects malformed unwrapped arrays loudly so boards.find never crashes', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input);
      if (url.endsWith('/api/v1/boards')) return jsonResponse([mockBoard]);
      if (url.endsWith('/api/v1/tasks')) return jsonResponse(mockTasks);
      return jsonResponse({ error: 'not found' }, 404);
    });

    await expect(listBoards()).rejects.toThrow(/expected JSON object envelope/i);
    await expect(listTasks()).rejects.toThrow(/expected JSON object envelope/i);
  });

  it('renders 5 Kanban columns, touched_paths chips, agent badges, and header telemetry from real DTO envelopes', async () => {
    const fetchSpy = createDefaultFetchMock();
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);

    expect(await screen.findByText('Wire Axum WebSocket live broadcaster')).toBeInTheDocument();
    expect(screen.getByText('Implement OpenCode hook adapter')).toBeInTheDocument();
    expect(screen.getByText('Verify Orca panel iframe bridge')).toBeInTheDocument();

    // 5 columns with exact labels
    for (const colLabel of ['Backlog', 'Todo', 'In Progress', 'Review', 'Done']) {
      expect(screen.getByRole('heading', { name: colLabel })).toBeInTheDocument();
    }

    // touched_paths chips & agent badges (claude, opencode, orca)
    const todoCol = screen.getByLabelText('Todo column');
    expect(within(todoCol).getByText('server/webui/src/api.ts')).toBeInTheDocument();
    expect(within(todoCol).getByText('crates/server/src/ws.rs')).toBeInTheDocument();
    expect(screen.getByText('wrapper/src/opencode.rs')).toBeInTheDocument();
    const inProgressCol = screen.getByLabelText('In Progress column');
    expect(within(inProgressCol).getByText('opencode')).toBeInTheDocument();
    const reviewCol = screen.getByLabelText('Review column');
    expect(within(reviewCol).getByText('orca')).toBeInTheDocument();

    // Header Scope/Auth badge & Live Cross-Pane Radar
    expect(await screen.findByTestId('scope-auth-badge')).toHaveTextContent('OIDC: penguintech');
    const radarBtn = screen.getByRole('button', { name: /Live Cross-Pane Radar/i });
    expect(radarBtn).toHaveTextContent('3');
    fireEvent.click(radarBtn);
    expect(await screen.findByText('Editing WebUI API client envelopes')).toBeInTheDocument();
    expect(screen.getByText('Running cargo deny check')).toBeInTheDocument();
  });

  it('toggles EA Mode and TPM Mode independently via PATCH /api/v1/modes', async () => {
    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(baseFetch);
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);

    const eaSwitch = await screen.findByRole('switch', { name: 'EA Mode' });
    const tpmSwitch = screen.getByRole('switch', { name: 'TPM Mode' });

    await waitFor(() => {
      expect(eaSwitch).toHaveAttribute('aria-checked', 'true');
      expect(tpmSwitch).toHaveAttribute('aria-checked', 'true');
    });

    fireEvent.click(eaSwitch);
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/modes',
        expect.objectContaining({
          method: 'PATCH',
          body: JSON.stringify({ ea: false, tpm: true }),
        })
      );
      expect(eaSwitch).toHaveAttribute('aria-checked', 'false');
    });

    fireEvent.click(tpmSwitch);
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/modes',
        expect.objectContaining({
          method: 'PATCH',
          body: JSON.stringify({ ea: false, tpm: false }),
        })
      );
      expect(tpmSwitch).toHaveAttribute('aria-checked', 'false');
    });
  });

  it('moves tasks across columns, opens TaskDrawer with notes, and handles GH Sync 501', async () => {
    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/tasks/task-1') && method === 'PATCH') {
        const patch = JSON.parse(String(init?.body ?? '{}')) as Partial<Task>;
        return jsonResponse({ task: { ...mockTasks[0], ...patch } });
      }
      if (url.endsWith('/api/v1/tasks/task-1/notes') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as {
          author: string;
          kind: Note['kind'];
          content: string;
        };
        return jsonResponse({
          note: {
            id: 'note-2',
            task_id: 'task-1',
            author: body.author,
            kind: body.kind,
            content: body.content,
            created_at: '2026-12-09T12:30:00Z',
          },
        });
      }
      if (url.endsWith('/api/v1/boards/board-1/sync') && method === 'POST') {
        return new Response('Not Implemented', { status: 501 });
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    await screen.findByText('Wire Axum WebSocket live broadcaster');

    fireEvent.click(screen.getByLabelText('Move Wire Axum WebSocket live broadcaster right'));
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/tasks/task-1',
        expect.objectContaining({
          method: 'PATCH',
          body: JSON.stringify({ status: 'in_progress' }),
        })
      );
    });

    fireEvent.click(screen.getByText('Wire Axum WebSocket live broadcaster'));
    expect(
      await screen.findByText('Broadcast channel wired, needs frontend reconnect verification.')
    ).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText('Handoff note content'), {
      target: { value: 'Verified WS reconnection under backoff.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Add Note' }));
    expect(await screen.findByText('Verified WS reconnection under backoff.')).toBeInTheDocument();

    fireEvent.click(screen.getByLabelText('Close drawer'));

    fireEvent.click(screen.getByRole('button', { name: /GH Sync/i }));
    expect(
      await screen.findByText('GitHub Projects sync is not configured for this board.')
    ).toBeInTheDocument();
  });

  it('supports dropping, claiming, and acknowledging Agent Handoff Packages', async () => {
    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/handoffs') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as Partial<Handoff>;
        return jsonResponse(
          {
            handoff: {
              id: 'handoff-2',
              status: 'pending',
              title: body.title ?? '',
              summary: body.summary ?? '',
              from_harness: body.from_harness ?? 'claude',
              to_harness: body.to_harness ?? 'agy',
              open_files: body.open_files ?? [],
              next_steps: body.next_steps ?? [],
              blocker_notes: body.blocker_notes ?? [],
              created_at: '2026-12-09T12:40:00Z',
            },
          },
          201
        );
      }
      if (url.endsWith('/api/v1/handoffs/handoff-1/ack') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as { action?: string; claimed_by?: string };
        return jsonResponse({
          handoff: {
            ...mockHandoffs[0],
            status: body.action === 'claim' ? 'claimed' : 'acknowledged',
            claimed_by: body.action === 'claim' ? body.claimed_by ?? 'codex' : mockHandoffs[0].claimed_by,
          },
        });
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    const tray = await screen.findByLabelText('Agent Handoff Packages');
    expect(within(tray).getByText('Verify WebUI DTO envelopes')).toBeInTheDocument();

    fireEvent.click(within(tray).getByRole('button', { name: /Claim/i }));
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/handoffs/handoff-1/ack',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ action: 'claim', claimed_by: 'codex' }),
        })
      );
      expect(within(tray).getByText('claimed')).toBeInTheDocument();
    });

    fireEvent.click(within(tray).getByRole('button', { name: /^Ack$/i }));
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/handoffs/handoff-1/ack',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ action: 'ack' }),
        })
      );
      expect(within(tray).getByText('acknowledged')).toBeInTheDocument();
    });

    fireEvent.click(within(tray).getByRole('button', { name: /Drop Package/i }));
    fireEvent.change(within(tray).getByLabelText('Package Title'), {
      target: { value: 'Review Skill Distiller cards' },
    });
    fireEvent.change(within(tray).getByLabelText('Context Summary'), {
      target: { value: 'SkillPackage markdown rendering is complete.' },
    });
    fireEvent.click(within(tray).getByRole('button', { name: 'Submit Package' }));

    expect(await within(tray).findByText('Review Skill Distiller cards')).toBeInTheDocument();
  });

  it('searches Memory & Graph via /api/v1/memories?q=, filters categories, and creates a Preference', async () => {
    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/memories') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as Partial<MemoryRecord>;
        return jsonResponse(
          {
            memory: {
              id: 'mem-3',
              title: body.title ?? '',
              content: body.content ?? '',
              kind: body.kind ?? 'preference',
              scope: body.scope ?? 'user',
              tags: body.tags ?? [],
              file_refs: body.file_refs ?? [],
              created_at: '2026-12-09T12:45:00Z',
            },
          },
          201
        );
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    fireEvent.click(screen.getByRole('tab', { name: /Memory & Graph/i }));

    expect(await screen.findByText('Use rustls with aws-lc-rs only')).toBeInTheDocument();
    expect(screen.getByText('aa-server HTTP bridge binds 127.0.0.1:3847')).toBeInTheDocument();
    expect(screen.getByText('enforces_rls_via')).toBeInTheDocument();

    // Filter Preferences vs Facts
    fireEvent.click(screen.getByRole('button', { name: /Preferences \(1\)/i }));
    expect(screen.getByText('Use rustls with aws-lc-rs only')).toBeInTheDocument();
    expect(screen.queryByText('aa-server HTTP bridge binds 127.0.0.1:3847')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /All \(2\)/i }));

    // Search querying /api/v1/memories?q=...
    fireEvent.change(screen.getByLabelText('Search memories'), { target: { value: 'rustls' } });
    fireEvent.click(screen.getByRole('button', { name: 'Search' }));
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/memories?q=rustls',
        expect.any(Object)
      );
    });

    // Inline create preference
    fireEvent.click(screen.getByRole('button', { name: /New Preference \/ Fact/i }));
    fireEvent.change(screen.getByLabelText('Title'), {
      target: { value: 'Prefer Vite 6 + Vitest' },
    });
    fireEvent.change(screen.getByLabelText('Content'), {
      target: { value: 'All WebUI tests run with Vitest and React Testing Library.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save Memory' }));

    expect(await screen.findByText('Prefer Vite 6 + Vitest')).toBeInTheDocument();
  });

  it('displays Team Lessons, Architectural Rules, and stale/clean Doc Watches, and creates new entries', async () => {
    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/lessons') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as Partial<MemoryRecord>;
        return jsonResponse(
          {
            lesson: {
              id: 'lesson-3',
              title: body.title ?? '',
              content: body.content ?? '',
              kind: body.kind ?? 'debugging',
              scope: body.scope ?? 'team',
              created_at: '2026-12-09T12:50:00Z',
            },
          },
          201
        );
      }
      if (url.endsWith('/api/v1/rules') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as Partial<RuleRecord>;
        return jsonResponse(
          {
            rule: {
              id: 'rule-2',
              code: body.code ?? 'SEC-NO-UNWRAP',
              title: body.title ?? '',
              description: body.description ?? '',
              pattern_glob: body.pattern_glob ?? '**/*.rs',
              match_expression: body.match_expression ?? '\\.unwrap\\(\\)',
              severity: body.severity ?? 'error',
              scope: body.scope ?? 'tenant',
              blocking: body.blocking ?? true,
              updated_at: '2026-12-09T12:55:00Z',
            },
          },
          201
        );
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    fireEvent.click(screen.getByRole('tab', { name: /Team Lessons & Guardrails/i }));

    expect(
      await screen.findByText('Envelope-strict REST parsing catches schema drift early')
    ).toBeInTheDocument();
    expect(screen.getByText('SEC-TLS-RUSTLS')).toBeInTheDocument();
    expect(screen.getByText('Dirty / Stale')).toBeInTheDocument();
    expect(screen.getByText('Clean')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Record Team Lesson/i }));
    fireEvent.change(screen.getByLabelText('Category'), { target: { value: 'debugging' } });
    fireEvent.change(screen.getByLabelText('Title'), {
      target: { value: 'Check Vitest env when WebSocket mocks run' },
    });
    fireEvent.change(screen.getByLabelText('Lesson Summary'), {
      target: { value: 'Stub WebSocket cleanly in jsdom.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save Lesson' }));

    expect(
      await screen.findByText('Check Vitest env when WebSocket mocks run')
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /\+ Add Rule/i }));
    fireEvent.change(screen.getByLabelText('Rule Code'), { target: { value: 'RUST-NO-UNWRAP' } });
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Ban unwrap in prod' } });
    fireEvent.change(screen.getByLabelText('Match Expression'), {
      target: { value: '\\.unwrap\\(\\)' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save Rule' }));

    expect(await screen.findByText('RUST-NO-UNWRAP')).toBeInTheDocument();
  });

  it('runs Distillation, approves SkillPackage, and dismisses RuleProposal in Skill Distiller', async () => {
    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/distill/run') && method === 'POST') {
        return jsonResponse({
          run_id: 'run-99',
          examined_events: 48,
          distilled_memories: [mockMemories[0]],
          candidate_packages: [
            {
              id: 'pkg-2',
              slug: 'handoff-claim-ack',
              name: 'Handoff Claim & Ack Protocol',
              version: '0.1.0',
              summary: 'Use /api/v1/handoffs/:id/ack for cross-pane claims.',
              instructions_markdown: '# Handoff Protocol\n\nClaim before editing.',
              scope: 'team',
              package_status: 1,
              trigger_globs: ['server/webui/src/**'],
            },
          ],
          rule_proposals: [],
        });
      }
      if (url.endsWith('/api/v1/skills/pkg-1/approve') && method === 'POST') {
        return jsonResponse({
          package: {
            ...mockPackages[0],
            package_status: 3,
            status: 'published',
          },
        });
      }
      if (url.endsWith('/api/v1/skills/prop-1/dismiss') && method === 'POST') {
        return jsonResponse({ ok: true });
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    fireEvent.click(screen.getByRole('tab', { name: /Skill Distiller/i }));

    expect(await screen.findByText('Rust DTO Envelope Discipline')).toBeInTheDocument();
    expect(screen.getByText(/Parse `\{ boards \}` and `\{ tasks \}` envelopes/)).toBeInTheDocument();

    // Run Distillation
    fireEvent.click(screen.getByRole('button', { name: /Run Distillation/i }));
    expect(await screen.findByText('Handoff Claim & Ack Protocol')).toBeInTheDocument();
    expect(screen.getByText('48')).toBeInTheDocument();

    // Approve & Write SkillPackage
    const pkgSection = screen.getByLabelText('Candidate Skill Packages');
    const pkgCard = within(pkgSection).getByText('Rust DTO Envelope Discipline').closest('article')!;
    fireEvent.click(within(pkgCard).getByRole('button', { name: /Approve & Write/i }));
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/skills/pkg-1/approve',
        expect.objectContaining({ method: 'POST' })
      );
      expect(within(pkgCard).getByRole('button', { name: /Published/i })).toBeDisabled();
    });

    // Dismiss RuleProposal
    const propSection = screen.getByLabelText('Candidate Rule Proposals');
    const propCard = within(propSection)
      .getByText('Forbid silent catch fallbacks in API clients')
      .closest('article')!;
    fireEvent.click(within(propCard).getByRole('button', { name: /Dismiss/i }));
    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/skills/prop-1/dismiss',
        expect.objectContaining({ method: 'POST' })
      );
      expect(
        screen.queryByText('Forbid silent catch fallbacks in API clients')
      ).not.toBeInTheDocument();
    });
  });

  it('auto-refreshes live state when WebSocket /ws delivers a server event', async () => {
    let wsInstance: { onopen?: () => void; onmessage?: (ev: MessageEvent) => void; close: () => void } | null = null;
    class MockWebSocket {
      onopen?: () => void;
      onmessage?: (ev: MessageEvent) => void;
      onclose?: () => void;
      onerror?: () => void;
      constructor(_url: string) {
        wsInstance = this;
        setTimeout(() => this.onopen?.(), 0);
      }
      close() {}
    }

    vi.stubGlobal('WebSocket', MockWebSocket);
    const fetchSpy = createDefaultFetchMock();
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    await screen.findByText('Wire Axum WebSocket live broadcaster');
    await waitFor(() => {
      expect(screen.getByTestId('ws-indicator')).toHaveTextContent('Live');
    });

    const callsBefore = fetchSpy.mock.calls.length;
    await act(async () => {
      wsInstance?.onmessage?.(
        new MessageEvent('message', {
          data: JSON.stringify({ event: 'task_updated', id: 'task-1' }),
        })
      );
    });

    await waitFor(() => {
      expect(fetchSpy.mock.calls.length).toBeGreaterThan(callsBefore);
    });
  });

  it('creates boards and tasks with real DTO envelopes and shows explicit error/retry states', async () => {
    let failBoardsOnce = true;
    let failNotesOnce = true;
    const baseFetch = createDefaultFetchMock();

    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/modes') && method === 'GET') {
        return jsonResponse({
          modes: { ea: true, tpm: false },
          auth_mode: 'local',
          tenant: 'default',
          team: 'default',
        });
      }
      if (url.endsWith('/api/v1/boards') && method === 'GET' && failBoardsOnce) {
        failBoardsOnce = false;
        return jsonResponse({ error: 'database unavailable' }, 503);
      }
      if (url.endsWith('/api/v1/boards') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as { name: string; repo?: string };
        return jsonResponse(
          {
            board: {
              id: 'board-2',
              name: body.name,
              repo: body.repo ?? null,
              created_at: '2026-12-09T13:00:00Z',
              updated_at: '2026-12-09T13:00:00Z',
            },
          },
          201
        );
      }
      if (url.endsWith('/api/v1/tasks') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as Partial<Task>;
        return jsonResponse(
          {
            task: {
              id: 'task-99',
              board_id: body.board_id ?? 'board-1',
              title: body.title ?? '',
              description: body.description ?? '',
              plan: body.plan ?? '',
              status: body.status ?? 'todo',
              priority: body.priority ?? 'medium',
              assigned_to: body.assigned_to ?? 'unassigned',
              touched_paths: body.touched_paths ?? [],
              created_at: '2026-12-09T13:05:00Z',
              updated_at: '2026-12-09T13:05:00Z',
            },
          },
          201
        );
      }
      if (url.includes('/api/v1/tasks/task-1/notes') && method === 'GET' && failNotesOnce) {
        failNotesOnce = false;
        return jsonResponse({ error: 'notes table locked' }, 500);
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);

    expect(await screen.findByText(/Failed to load boards: database unavailable/i)).toBeInTheDocument();
    expect(await screen.findByTestId('scope-auth-badge')).toHaveTextContent('Local');

    fireEvent.click(screen.getByRole('button', { name: 'Retry Boards' }));
    expect(await screen.findByText('Wire Axum WebSocket live broadcaster')).toBeInTheDocument();

    // Create a new task with touched_paths
    fireEvent.click(screen.getByRole('button', { name: 'New Task' }));
    fireEvent.change(screen.getByLabelText('Title'), {
      target: { value: 'Verify RLS policy isolation' },
    });
    fireEvent.change(screen.getByLabelText('Touched Paths (comma-separated)'), {
      target: { value: 'migrations/001_init.sql' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Create Task' }));

    expect(await screen.findByText('Verify RLS policy isolation')).toBeInTheDocument();
    expect(screen.getByText('migrations/001_init.sql')).toBeInTheDocument();

    // Open TaskDrawer and verify notes error does not fail silently
    fireEvent.click(screen.getByText('Wire Axum WebSocket live broadcaster'));
    expect(await screen.findByText('notes table locked')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(
      await screen.findByText('Broadcast channel wired, needs frontend reconnect verification.')
    ).toBeInTheDocument();
  });

  it('renders 5-minute TTL pills on done tasks, [PLAN] indicators, and refreshes every 15s until unmount', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const doneTasks: Task[] = [
      ...mockTasks,
      {
        id: 'task-done-4m',
        board_id: 'board-1',
        title: 'Finish Step 5 smoke gate',
        description: 'Completed recently.',
        plan: '1. Verify build\n2. Close card',
        status: 'done',
        priority: 'medium',
        assigned_to: 'claude',
        completed_age_secs: 60,
        expires_in_secs: 240,
        created_at: '2026-12-09T12:00:00Z',
        updated_at: '2026-12-09T12:59:00Z',
      },
      {
        id: 'task-done-45s',
        board_id: 'board-1',
        title: 'Clean stale temp fixtures',
        description: 'Expiring soon.',
        plan: '   ',
        status: 'done',
        priority: 'low',
        assigned_to: 'agy',
        completed_age_secs: 255,
        expires_in_secs: 45,
        created_at: '2026-12-09T12:00:00Z',
        updated_at: '2026-12-09T12:55:45Z',
      },
      {
        id: 'task-done-0s',
        board_id: 'board-1',
        title: 'Rotate expired session cache',
        description: 'At zero TTL.',
        status: 'done',
        priority: 'low',
        assigned_to: 'codex',
        completed_age_secs: 300,
        expires_in_secs: 0,
        created_at: '2026-12-09T12:00:00Z',
        updated_at: '2026-12-09T12:55:00Z',
      },
    ];

    const baseFetch = createDefaultFetchMock();
    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url.includes('/api/v1/tasks') && method === 'GET') {
        return jsonResponse({ tasks: doneTasks });
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    const { unmount } = render(<App />);

    const doneCol = await screen.findByLabelText('Done column');
    expect(await within(doneCol).findByText('Finish Step 5 smoke gate')).toBeInTheDocument();
    expect(within(doneCol).getByText('⏱ 4m left')).toBeInTheDocument();
    expect(within(doneCol).getByText('⏱ 45s left')).toHaveClass('done-ttl-pill', 'expiring');
    expect(within(doneCol).getByText('Aging off')).toBeInTheDocument();

    // [PLAN] pill appears only when task.plan?.trim() is non-empty
    const cardWithPlan = within(doneCol).getByText('Finish Step 5 smoke gate').closest('article')!;
    const cardWithBlankPlan = within(doneCol)
      .getByText('Clean stale temp fixtures')
      .closest('article')!;
    expect(within(cardWithPlan).getByText('[PLAN]')).toBeInTheDocument();
    expect(within(cardWithBlankPlan).queryByText('[PLAN]')).not.toBeInTheDocument();

    const taskGetCount = () =>
      fetchSpy.mock.calls.filter(([u, opts]) => {
        const method = (opts?.method ?? 'GET').toUpperCase();
        return String(u).includes('/api/v1/tasks') && method === 'GET';
      }).length;

    const beforeInterval = taskGetCount();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_100);
    });
    expect(taskGetCount()).toBeGreaterThan(beforeInterval);

    const afterInterval = taskGetCount();
    unmount();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_100);
    });
    expect(taskGetCount()).toBe(afterInterval);
  });

  it('clicks Sync .TODO / .PLAN to POST import-todo-plan, shows banner, and refreshes tasks', async () => {
    let imported = false;
    let failImport = false;
    const baseFetch = createDefaultFetchMock();

    const fetchSpy = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();

      if (url.endsWith('/api/v1/boards/board-1/import-todo-plan') && method === 'POST') {
        if (failImport) {
          return jsonResponse({ error: 'workspace .TODO missing' }, 500);
        }
        imported = true;
        return jsonResponse({
          ok: true,
          message: 'Imported 1 task and attached .PLAN.',
          report: { created: 1, updated: 0, summary: 'Imported 1 task' },
        });
      }
      if (url.includes('/api/v1/tasks') && method === 'GET') {
        const tasks = imported
          ? [
              ...mockTasks,
              {
                id: 'task-imported-1',
                board_id: 'board-1',
                title: 'Imported Step 6 WebUI sync item',
                description: 'Loaded from .TODO',
                plan: 'Sync board controls',
                status: 'todo',
                priority: 'high',
                assigned_to: 'agy',
                created_at: '2026-12-09T13:10:00Z',
                updated_at: '2026-12-09T13:10:00Z',
              },
            ]
          : mockTasks;
        return jsonResponse({ tasks });
      }
      return baseFetch(input, init);
    });
    vi.stubGlobal('fetch', fetchSpy);

    render(<App />);
    await screen.findByText('Wire Axum WebSocket live broadcaster');

    const importBtn = screen.getByRole('button', { name: /Sync \.TODO \/ \.PLAN/i });
    fireEvent.click(importBtn);

    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith(
        '/api/v1/boards/board-1/import-todo-plan',
        expect.objectContaining({ method: 'POST' })
      );
    });

    const banner = await screen.findByRole('status');
    expect(banner).toHaveTextContent('Imported 1 task and attached .PLAN.');
    expect(banner).toHaveClass('success');
    expect(await screen.findByText('Imported Step 6 WebUI sync item')).toBeInTheDocument();

    // Error response surfaces an error banner cleanly without crashing
    failImport = true;
    fireEvent.click(screen.getByRole('button', { name: /Sync \.TODO \/ \.PLAN/i }));
    await waitFor(() => {
      expect(screen.getByRole('status')).toHaveTextContent('workspace .TODO missing');
      expect(screen.getByRole('status')).toHaveClass('error');
    });

    // Direct API helper coverage for { ok, message, report } and 501 handling
    vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(
      jsonResponse({
        ok: true,
        message: 'Parsed report cleanly',
        report: { imported: 2 },
      })
    );
    await expect(importTodoPlan('board-1')).resolves.toEqual({
      ok: true,
      message: 'Parsed report cleanly',
      report: { imported: 2 },
    });

    vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(
      new Response('Not Implemented', { status: 501 })
    );
    await expect(importTodoPlan('board-1')).resolves.toEqual({
      ok: false,
      unconfigured: true,
      message: 'Workspace .TODO / .PLAN import is not configured for this board.',
    });
  });
});
