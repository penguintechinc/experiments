/**
 * Core domain types, enum normalization helpers, and server DTO definitions
 * shared across the Agentic Assistant WebUI.
 */

/** Top-level navigation tabs in the Agentic Assistant WebUI. */
export type AppTab = 'kanban' | 'memory' | 'lessons' | 'distiller';

/** Workflow column identifiers for the 5-column Kanban board. */
export type TaskStatus = 'backlog' | 'todo' | 'in_progress' | 'review' | 'done';

/** Priority levels for Kanban tasks. */
export type TaskPriority = 'low' | 'medium' | 'high' | 'urgent' | 'critical';

/** Supported coding agent harnesses and human/unassigned assignees. */
export type AgentProvider =
  | 'claude'
  | 'codex'
  | 'agy'
  | 'opencode'
  | 'orca'
  | 'human'
  | 'unassigned';

/** Classification for task-level notes inside the task drawer. */
export type NoteKind = 'handoff' | 'plan' | 'blocker' | 'review' | 'note';

/** Visibility scope levels matching protocol ScopeCode values. */
export type ScopeLevel = 'global' | 'tenant' | 'team' | 'workspace' | 'user' | 'session';

/** Independent assistant operating mode toggles. */
export interface AssistantModes {
  ea: boolean;
  tpm: boolean;
}

/** Active operating modes and auth/scope metadata returned by /api/v1/modes. */
export interface ModesStatus {
  modes: AssistantModes;
  auth_mode: string;
  tenant: string;
  team: string;
}

/** Input payload sent to PATCH /api/v1/modes. */
export interface UpdateModesInput {
  ea?: boolean;
  tpm?: boolean;
}

/** Health response payload returned by GET /api/v1/health. */
export interface HealthResponse {
  status: string;
  version?: string;
  service?: string;
  uptime_seconds?: number;
}

/** Kanban board record. */
export interface Board {
  id: string;
  name: string;
  repo?: string | null;
  gh_project_number?: number | null;
  gh_org?: string | null;
  created_at: string;
  updated_at: string;
}

/** Kanban task card record. */
export interface Task {
  id: string;
  board_id: string;
  title: string;
  description: string;
  plan?: string;
  status: TaskStatus;
  priority: TaskPriority;
  assigned_to: string;
  branch?: string | null;
  touched_paths?: string[];
  linked_files?: string[];
  tags?: string[];
  gh_item_id?: string | null;
  gh_issue_number?: number | null;
  completed_age_secs?: number | null;
  expires_in_secs?: number | null;
  created_at: string;
  updated_at: string;
}

/** Task drawer note record. */
export interface Note {
  id: string;
  task_id: string;
  author: string;
  kind: NoteKind;
  content: string;
  created_at: string;
}

/** Structured cross-pane agent handoff package. */
export interface Handoff {
  id: string;
  tenant_id?: string;
  team_id?: string;
  workspace_id?: string;
  from_session_id?: string;
  to_session_id?: string;
  from_pane_id?: string;
  to_pane_id?: string;
  from_harness?: string | number;
  to_harness?: string | number;
  status?: string;
  status_code?: number;
  claimed_by?: string | null;
  title: string;
  summary: string;
  open_files?: string[];
  next_steps?: string[];
  blocker_notes?: string[];
  task_ids?: string[];
  memory_ids?: string[];
  created_at?: string;
  created_at_unix_ms?: number;
  expires_at?: string;
  expires_at_unix_ms?: number;
}

/** Live pane activity entry powering the Cross-Pane Situational Radar. */
export interface PaneActivity {
  id: string;
  tenant_id?: string;
  team_id?: string;
  workspace_id?: string;
  session_id?: string;
  pane_id: string;
  user_id?: string;
  harness?: string;
  harness_kind?: number | string;
  domain_code?: number;
  activity_kind?: string;
  summary: string;
  active_file_path?: string;
  tool_name?: string;
  git_branch?: string;
  touched_paths?: string[];
  status?: string;
  status_code?: number;
  occurred_at?: string;
  occurred_at_unix_ms?: number;
}

/** Persisted memory or team lesson record. */
export interface MemoryRecord {
  id: string;
  tenant_id?: string;
  team_id?: string | null;
  workspace_id?: string | null;
  user_id?: string | null;
  scope?: string;
  scope_code?: number;
  domain?: string;
  domain_code?: number;
  status?: string;
  status_code?: number;
  kind?: string;
  lesson_kind?: number | string;
  title: string;
  content: string;
  tags?: string[];
  file_refs?: string[];
  relevance_score?: number;
  recall_count?: number;
  sanitized?: boolean;
  created_at?: string;
  updated_at?: string;
  created_at_unix_ms?: number;
  updated_at_unix_ms?: number;
}

/** Entity-relationship edge returned alongside memory graph queries. */
export interface MemoryEdge {
  id: string;
  source: string;
  relation: string;
  target: string;
  scope?: string;
  scope_code?: number;
  confidence?: number;
  memory_id?: string;
  created_at?: string;
  created_at_unix_ms?: number;
}

/** Memory query envelope carrying memories and optional graph relationship edges. */
export interface MemoriesResult {
  memories: MemoryRecord[];
  edges: MemoryEdge[];
}

/** Architectural guardrail rule record. */
export interface RuleRecord {
  id: string;
  tenant_id?: string;
  team_id?: string;
  workspace_id?: string;
  code: string;
  title: string;
  description: string;
  pattern_glob: string;
  match_expression: string;
  scope?: string;
  scope_code?: number;
  domain?: string;
  domain_code?: number;
  severity?: string;
  severity_code?: number;
  status?: string;
  status_code?: number;
  blocking: boolean;
  tags?: string[];
  updated_at?: string;
  updated_at_unix_ms?: number;
}

/** Documentation parity watch record tracking code globs against a target doc path. */
export interface DocWatch {
  id: string;
  tenant_id?: string;
  workspace_id?: string;
  title: string;
  doc_path: string;
  watched_code_globs: string[];
  expected_section?: string;
  severity?: string;
  severity_code?: number;
  status?: string;
  status_code?: number;
  last_doc_hash?: string;
  last_code_hash?: string;
  is_stale?: boolean;
  dirty?: boolean;
  last_verified?: string;
  last_verified_unix_ms?: number;
}

/** Combined rules and doc watches payload returned by GET /api/v1/rules. */
export interface RulesAndWatches {
  rules: RuleRecord[];
  doc_watches: DocWatch[];
}

/** Distilled skill package preview awaiting approval or already published. */
export interface SkillPackage {
  id: string;
  tenant_id?: string;
  team_id?: string;
  workspace_id?: string;
  slug: string;
  name: string;
  version: string;
  summary: string;
  instructions_markdown: string;
  scope?: string;
  scope_code?: number;
  domain?: string;
  domain_code?: number;
  package_status?: number | string;
  status?: string;
  trigger_globs?: string[];
  source_memory_ids?: string[];
  rule_ids?: string[];
  created_at?: string;
  updated_at?: string;
  created_at_unix_ms?: number;
  updated_at_unix_ms?: number;
}

/** Distilled rule proposal awaiting human review or promotion. */
export interface RuleProposal {
  id: string;
  tenant_id?: string;
  workspace_id?: string;
  title: string;
  rationale: string;
  proposed_rule_code: string;
  proposed_pattern_glob: string;
  proposed_match_expression: string;
  instructions_markdown?: string;
  lesson_kind?: number | string;
  severity?: string;
  severity_code?: number;
  proposal_status?: number | string;
  status?: string;
  source_memory_ids?: string[];
  confidence?: number;
  created_at?: string;
  created_at_unix_ms?: number;
}

/** Combined skill distiller payload returned by GET /api/v1/skills. */
export interface SkillsOverview {
  packages: SkillPackage[];
  proposals: RuleProposal[];
}

/** Result payload returned by POST /api/v1/distill/run. */
export interface DistillRunResult {
  run_id?: string;
  examined_events: number;
  distilled_memories: MemoryRecord[];
  candidate_packages: SkillPackage[];
  rule_proposals: RuleProposal[];
  completed_at_unix_ms?: number;
}

/** Payload for creating a new Kanban board. */
export interface CreateBoardInput {
  name: string;
  repo?: string;
  gh_org?: string;
  gh_project_number?: number;
}

/** Payload for creating a new Kanban task. */
export interface CreateTaskInput {
  board_id: string;
  title: string;
  description?: string;
  plan?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  assigned_to?: string;
  branch?: string;
  touched_paths?: string[];
}

/** Partial patch payload for updating a Kanban task. */
export interface UpdateTaskInput {
  title?: string;
  description?: string;
  plan?: string;
  status?: TaskStatus;
  priority?: TaskPriority;
  assigned_to?: string;
  branch?: string | null;
  touched_paths?: string[];
}

/** Payload for creating a task note. */
export interface CreateNoteInput {
  author: string;
  kind?: NoteKind;
  content: string;
}

/** Payload for dropping a new agent handoff package. */
export interface CreateHandoffInput {
  title: string;
  summary: string;
  from_harness?: string;
  to_harness?: string;
  to_pane_id?: string;
  open_files?: string[];
  next_steps?: string[];
  blocker_notes?: string[];
  task_ids?: string[];
}

/** Action payload sent to POST /api/v1/handoffs/:id/ack for Claim or Ack. */
export interface AckHandoffInput {
  action: 'claim' | 'ack';
  claimed_by?: string;
}

/** Payload for creating a user/team/tenant preference or fact memory. */
export interface CreateMemoryInput {
  title: string;
  content: string;
  kind: 'preference' | 'fact';
  scope: ScopeLevel;
  tags?: string[];
  file_refs?: string[];
}

/** Payload for creating a shared team lesson via POST /api/v1/lessons. */
export interface CreateLessonInput {
  title: string;
  content: string;
  kind: 'worked_well' | 'anti_pattern' | 'debugging' | 'workflow' | 'convention' | 'architecture' | 'security';
  scope: ScopeLevel;
  tags?: string[];
  file_refs?: string[];
}

/** Payload for creating an architectural rule via POST /api/v1/rules. */
export interface CreateRuleInput {
  code: string;
  title: string;
  description: string;
  pattern_glob: string;
  match_expression: string;
  severity: string;
  scope: ScopeLevel;
  blocking: boolean;
}

/** Result returned by triggering GitHub Projects sync or .TODO/.PLAN import on a board. */
export interface SyncResult {
  ok: boolean;
  unconfigured?: boolean;
  message: string;
  report?: Record<string, unknown> | null;
}

/** Canonical 5-column Kanban layout metadata. */
export const COLUMNS: { id: TaskStatus; label: string; accent: string }[] = [
  { id: 'backlog', label: 'Backlog', accent: '#64748b' },
  { id: 'todo', label: 'Todo', accent: '#3b82f6' },
  { id: 'in_progress', label: 'In Progress', accent: '#f59e0b' },
  { id: 'review', label: 'Review', accent: '#a855f7' },
  { id: 'done', label: 'Done', accent: '#10b981' },
];

/** Canonical list of supported task priorities. */
export const PRIORITIES: TaskPriority[] = ['low', 'medium', 'high', 'urgent', 'critical'];

/** Canonical list of supported agent providers and human/unassigned states. */
export const AGENT_PROVIDERS: AgentProvider[] = [
  'claude',
  'codex',
  'agy',
  'opencode',
  'orca',
  'human',
  'unassigned',
];

/** Canonical list of active coding harness names tracked in the Live Cross-Pane Radar. */
export const RADAR_HARNESSES: AgentProvider[] = [
  'claude',
  'codex',
  'agy',
  'opencode',
  'orca',
];

/** Canonical list of task drawer note kinds. */
export const NOTE_KINDS: NoteKind[] = ['handoff', 'plan', 'blocker', 'review', 'note'];

const HARNESS_CODE_MAP: Record<number, AgentProvider> = {
  1: 'claude',
  2: 'agy',
  3: 'codex',
  4: 'opencode',
  5: 'agy',
  6: 'agy',
  7: 'orca',
  8: 'orca',
  9: 'orca',
};

const SCOPE_CODE_MAP: Record<number, ScopeLevel> = {
  1: 'global',
  2: 'tenant',
  3: 'team',
  4: 'workspace',
  5: 'user',
  6: 'session',
};

const LESSON_KIND_CODE_MAP: Record<number, string> = {
  1: 'convention',
  2: 'anti_pattern',
  3: 'architecture',
  4: 'debugging',
  5: 'workflow',
  6: 'security',
  7: 'preference',
};

const SEVERITY_CODE_MAP: Record<number, string> = {
  1: 'hint',
  2: 'info',
  3: 'warning',
  4: 'error',
  5: 'critical',
};

const PACKAGE_STATUS_CODE_MAP: Record<number, string> = {
  1: 'candidate',
  2: 'staging',
  3: 'published',
  4: 'deprecated',
  5: 'revoked',
};

const PROPOSAL_STATUS_CODE_MAP: Record<number, string> = {
  1: 'pending',
  2: 'approved',
  3: 'rejected',
  4: 'applied',
  5: 'superseded',
};

/**
 * Normalizes a string or numeric harness identifier into a UI AgentProvider badge key.
 */
export function normalizeAgentProvider(raw?: string | number | null): AgentProvider {
  if (typeof raw === 'number') {
    return HARNESS_CODE_MAP[raw] ?? 'unassigned';
  }
  const normalized = (raw ?? '').trim().toLowerCase().replace(/-/g, '_');
  if (!normalized || normalized === 'unassigned') return 'unassigned';
  if (normalized === 'claude' || normalized === 'claude_code') return 'claude';
  if (normalized === 'codex' || normalized === 'openai_codex') return 'codex';
  if (normalized === 'agy' || normalized === 'gemini' || normalized === 'gemini_cli' || normalized === 'antigravity') {
    return 'agy';
  }
  if (normalized === 'opencode' || normalized === 'open_code') return 'opencode';
  if (normalized === 'orca') return 'orca';
  if (normalized === 'human' || normalized === 'user') return 'human';
  return 'unassigned';
}

/**
 * Normalizes task status values (including proto `in_review` or integer codes) to the 5 board columns.
 */
export function normalizeTaskStatus(raw?: string | number | null): TaskStatus {
  if (typeof raw === 'number') {
    switch (raw) {
      case 1:
        return 'backlog';
      case 2:
      case 4:
        return 'todo';
      case 3:
        return 'in_progress';
      case 5:
        return 'review';
      case 6:
      case 7:
        return 'done';
      default:
        return 'todo';
    }
  }
  const normalized = (raw ?? '').trim().toLowerCase().replace(/-/g, '_');
  if (normalized === 'in_review' || normalized === 'review') return 'review';
  if (normalized === 'backlog') return 'backlog';
  if (normalized === 'in_progress') return 'in_progress';
  if (normalized === 'done') return 'done';
  return 'todo';
}

/**
 * Extracts touched file paths from a task, supporting both `touched_paths` and `linked_files`.
 */
export function getTaskTouchedPaths(task: Task): string[] {
  if (Array.isArray(task.touched_paths) && task.touched_paths.length > 0) {
    return task.touched_paths;
  }
  if (Array.isArray(task.linked_files) && task.linked_files.length > 0) {
    return task.linked_files;
  }
  return [];
}

/**
 * Normalizes a string or numeric `scope_code` into a human-readable scope label.
 */
export function resolveScopeLabel(scope?: string | null, scopeCode?: number): ScopeLevel {
  if (scope) {
    const lower = scope.trim().toLowerCase();
    if (
      lower === 'global' ||
      lower === 'tenant' ||
      lower === 'team' ||
      lower === 'workspace' ||
      lower === 'user' ||
      lower === 'session'
    ) {
      return lower;
    }
  }
  if (typeof scopeCode === 'number' && SCOPE_CODE_MAP[scopeCode]) {
    return SCOPE_CODE_MAP[scopeCode];
  }
  return 'workspace';
}

/**
 * Resolves a memory or lesson kind string from either `kind` or `lesson_kind` code/label.
 */
export function resolveMemoryKind(record: Pick<MemoryRecord, 'kind' | 'lesson_kind' | 'tags'>): string {
  if (record.kind && record.kind.trim()) {
    return record.kind.trim().toLowerCase().replace(/-/g, '_');
  }
  if (typeof record.lesson_kind === 'number' && LESSON_KIND_CODE_MAP[record.lesson_kind]) {
    return LESSON_KIND_CODE_MAP[record.lesson_kind];
  }
  if (typeof record.lesson_kind === 'string' && record.lesson_kind.trim()) {
    return record.lesson_kind.trim().toLowerCase().replace(/-/g, '_');
  }
  if (record.tags?.some((t) => t.toLowerCase() === 'preference')) {
    return 'preference';
  }
  return 'fact';
}

/**
 * Resolves severity label from string or numeric `severity_code`.
 */
export function resolveSeverityLabel(severity?: string, severityCode?: number): string {
  if (severity && severity.trim()) return severity.trim().toLowerCase();
  if (typeof severityCode === 'number' && SEVERITY_CODE_MAP[severityCode]) {
    return SEVERITY_CODE_MAP[severityCode];
  }
  return 'info';
}

/**
 * Resolves package status label from string or numeric `package_status`.
 */
export function resolvePackageStatus(pkg: Pick<SkillPackage, 'status' | 'package_status'>): string {
  if (pkg.status && pkg.status.trim()) return pkg.status.trim().toLowerCase();
  if (typeof pkg.package_status === 'string' && pkg.package_status.trim()) {
    return pkg.package_status.trim().toLowerCase();
  }
  if (typeof pkg.package_status === 'number' && PACKAGE_STATUS_CODE_MAP[pkg.package_status]) {
    return PACKAGE_STATUS_CODE_MAP[pkg.package_status];
  }
  return 'candidate';
}

/**
 * Resolves rule proposal status label from string or numeric `proposal_status`.
 */
export function resolveProposalStatus(proposal: Pick<RuleProposal, 'status' | 'proposal_status'>): string {
  if (proposal.status && proposal.status.trim()) return proposal.status.trim().toLowerCase();
  if (typeof proposal.proposal_status === 'string' && proposal.proposal_status.trim()) {
    return proposal.proposal_status.trim().toLowerCase();
  }
  if (typeof proposal.proposal_status === 'number' && PROPOSAL_STATUS_CODE_MAP[proposal.proposal_status]) {
    return PROPOSAL_STATUS_CODE_MAP[proposal.proposal_status];
  }
  return 'pending';
}

/**
 * Resolves handoff status string (`pending`, `claimed`, `acknowledged`, `expired`).
 */
export function resolveHandoffStatus(handoff: Pick<Handoff, 'status' | 'status_code' | 'claimed_by'>): string {
  if (handoff.status && handoff.status.trim()) {
    return handoff.status.trim().toLowerCase();
  }
  if (handoff.claimed_by) {
    return 'claimed';
  }
  if (handoff.status_code === 2) return 'archived';
  if (handoff.status_code === 3) return 'claimed';
  if (handoff.status_code === 4) return 'acknowledged';
  return 'pending';
}

/**
 * Formats either an ISO timestamp string or Unix millisecond timestamp cleanly.
 */
export function formatTimestamp(iso?: string, unixMs?: number): string {
  if (iso && iso.trim()) {
    const parsed = new Date(iso);
    return Number.isNaN(parsed.getTime()) ? iso : parsed.toLocaleString();
  }
  if (typeof unixMs === 'number' && unixMs > 0) {
    return new Date(unixMs).toLocaleString();
  }
  return '—';
}
