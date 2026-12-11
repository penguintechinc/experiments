/**
 * Centralized React hook coordinating server state, WebSocket live refresh,
 * operating modes, Kanban/Handoffs, Memory & Graph, Lessons & Rules, and Skill Distiller.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ackHandoff,
  approveSkill,
  claimHandoff,
  connectAssistantWs,
  createBoard,
  createHandoff,
  createLesson,
  createMemory,
  createRule,
  createTask,
  deleteTask,
  dismissSkill,
  getHealth,
  getModes,
  importTodoPlan,
  listBoards,
  listHandoffs,
  listLessons,
  listMemories,
  listPanes,
  listRules,
  listSkills,
  listTasks,
  runDistillation,
  syncBoard,
  updateModes,
  updateTask,
  type WsStatus,
} from '../api';
import type {
  AppTab,
  Board,
  CreateBoardInput,
  CreateHandoffInput,
  CreateLessonInput,
  CreateMemoryInput,
  CreateRuleInput,
  CreateTaskInput,
  DistillRunResult,
  DocWatch,
  Handoff,
  HealthResponse,
  MemoryEdge,
  MemoryRecord,
  ModesStatus,
  PaneActivity,
  RuleProposal,
  RuleRecord,
  ScopeLevel,
  SkillPackage,
  Task,
  TaskStatus,
  UpdateTaskInput,
} from '../types';

/** Transient status notification shown below the header bar. */
export interface BannerState {
  tone: 'info' | 'success' | 'warning' | 'error';
  message: string;
}

/** Section-level loading and error tracking for explicit UI feedback. */
export interface SectionState {
  loading: boolean;
  error: string | null;
}

const DEFAULT_MODES_STATUS: ModesStatus = {
  modes: { ea: true, tpm: true },
  auth_mode: 'local',
  tenant: 'default',
  team: 'default',
};

/**
 * Coordinates all API calls, live WebSocket auto-refresh, and optimistic UI updates
 * for the Agentic Assistant WebUI.
 */
export function useAssistantData(activeTab: AppTab) {
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [healthError, setHealthError] = useState<string | null>(null);

  const [modesStatus, setModesStatus] = useState<ModesStatus>(DEFAULT_MODES_STATUS);
  const [modesLoaded, setModesLoaded] = useState(false);
  const [modesUpdating, setModesUpdating] = useState(false);
  const [modesError, setModesError] = useState<string | null>(null);

  const [wsStatus, setWsStatus] = useState<WsStatus>('disconnected');
  const [banner, setBanner] = useState<BannerState | null>(null);

  // Live Cross-Pane Radar
  const [panes, setPanes] = useState<PaneActivity[]>([]);
  const [panesState, setPanesState] = useState<SectionState>({ loading: true, error: null });

  // Kanban & Handoffs
  const [boards, setBoards] = useState<Board[]>([]);
  const [boardsState, setBoardsState] = useState<SectionState>({ loading: true, error: null });
  const [activeBoardId, setActiveBoardId] = useState<string>('');
  const [assigneeFilter, setAssigneeFilter] = useState<string>('');
  const [tasks, setTasks] = useState<Task[]>([]);
  const [tasksState, setTasksState] = useState<SectionState>({ loading: false, error: null });
  const [syncingBoard, setSyncingBoard] = useState(false);
  const [importingTodoPlan, setImportingTodoPlan] = useState(false);

  const [handoffs, setHandoffs] = useState<Handoff[]>([]);
  const [handoffsState, setHandoffsState] = useState<SectionState>({ loading: true, error: null });

  // Memory & Graph
  const [memories, setMemories] = useState<MemoryRecord[]>([]);
  const [memoryEdges, setMemoryEdges] = useState<MemoryEdge[]>([]);
  const [memoriesState, setMemoriesState] = useState<SectionState>({ loading: false, error: null });
  const [memoryQuery, setMemoryQuery] = useState<string>('');
  const [memoryScopeFilter, setMemoryScopeFilter] = useState<ScopeLevel | ''>('');

  // Team Lessons & Guardrails
  const [lessons, setLessons] = useState<MemoryRecord[]>([]);
  const [lessonsState, setLessonsState] = useState<SectionState>({ loading: false, error: null });
  const [rules, setRules] = useState<RuleRecord[]>([]);
  const [docWatches, setDocWatches] = useState<DocWatch[]>([]);
  const [rulesState, setRulesState] = useState<SectionState>({ loading: false, error: null });

  // Skill Distiller
  const [packages, setPackages] = useState<SkillPackage[]>([]);
  const [proposals, setProposals] = useState<RuleProposal[]>([]);
  const [skillsState, setSkillsState] = useState<SectionState>({ loading: false, error: null });
  const [distilling, setDistilling] = useState(false);
  const [lastDistillRun, setLastDistillRun] = useState<DistillRunResult | null>(null);

  const activeTabRef = useRef(activeTab);
  activeTabRef.current = activeTab;

  const fetchHealthAndModes = useCallback(async () => {
    try {
      const h = await getHealth();
      setHealth(h);
      setHealthError(null);
    } catch (err) {
      setHealthError(err instanceof Error ? err.message : 'Health check failed');
    }

    try {
      const m = await getModes();
      setModesStatus(m);
      setModesLoaded(true);
      setModesError(null);
    } catch (err) {
      setModesError(err instanceof Error ? err.message : 'Failed to load assistant modes');
    }
  }, []);

  const fetchPanes = useCallback(async () => {
    try {
      const items = await listPanes();
      setPanes(items);
      setPanesState({ loading: false, error: null });
    } catch (err) {
      setPanesState({
        loading: false,
        error: err instanceof Error ? err.message : 'Failed to load live pane radar',
      });
    }
  }, []);

  const fetchBoards = useCallback(async () => {
    try {
      const list = await listBoards();
      setBoards(list);
      setBoardsState({ loading: false, error: null });
      setActiveBoardId((prev) => {
        if (prev && list.some((b) => b.id === prev)) return prev;
        return list[0]?.id ?? '';
      });
    } catch (err) {
      setBoardsState({
        loading: false,
        error: err instanceof Error ? err.message : 'Failed to load boards',
      });
    }
  }, []);

  const fetchTasks = useCallback(async (silent = false) => {
    if (!activeBoardId) {
      setTasks([]);
      setTasksState({ loading: false, error: null });
      return;
    }
    if (!silent) {
      setTasksState((prev) => ({ ...prev, loading: true, error: null }));
    }
    try {
      const list = await listTasks({
        board_id: activeBoardId,
        assigned_to: assigneeFilter || undefined,
      });
      setTasks(list);
      setTasksState({ loading: false, error: null });
    } catch (err) {
      setTasksState({
        loading: false,
        error: err instanceof Error ? err.message : 'Failed to load tasks',
      });
    }
  }, [activeBoardId, assigneeFilter]);

  const fetchHandoffs = useCallback(async () => {
    try {
      const list = await listHandoffs();
      setHandoffs(list);
      setHandoffsState({ loading: false, error: null });
    } catch (err) {
      setHandoffsState({
        loading: false,
        error: err instanceof Error ? err.message : 'Failed to load handoff packages',
      });
    }
  }, []);

  const fetchMemories = useCallback(
    async (overrides?: { q?: string; scope?: ScopeLevel | '' }) => {
      const q = overrides?.q !== undefined ? overrides.q : memoryQuery;
      const scope = overrides?.scope !== undefined ? overrides.scope : memoryScopeFilter;
      setMemoriesState((prev) => ({ ...prev, loading: true, error: null }));
      try {
        const res = await listMemories({ q, scope });
        setMemories(res.memories);
        setMemoryEdges(res.edges);
        setMemoriesState({ loading: false, error: null });
      } catch (err) {
        setMemoriesState({
          loading: false,
          error: err instanceof Error ? err.message : 'Failed to load memories',
        });
      }
    },
    [memoryQuery, memoryScopeFilter]
  );

  const fetchLessonsAndRules = useCallback(async () => {
    setLessonsState((prev) => ({ ...prev, loading: true, error: null }));
    setRulesState((prev) => ({ ...prev, loading: true, error: null }));

    const [lessonsRes, rulesRes] = await Promise.allSettled([listLessons(), listRules()]);

    if (lessonsRes.status === 'fulfilled') {
      setLessons(lessonsRes.value);
      setLessonsState({ loading: false, error: null });
    } else {
      setLessonsState({
        loading: false,
        error:
          lessonsRes.reason instanceof Error
            ? lessonsRes.reason.message
            : 'Failed to load team lessons',
      });
    }

    if (rulesRes.status === 'fulfilled') {
      setRules(rulesRes.value.rules);
      setDocWatches(rulesRes.value.doc_watches);
      setRulesState({ loading: false, error: null });
    } else {
      setRulesState({
        loading: false,
        error:
          rulesRes.reason instanceof Error
            ? rulesRes.reason.message
            : 'Failed to load architectural rules',
      });
    }
  }, []);

  const fetchSkills = useCallback(async () => {
    setSkillsState((prev) => ({ ...prev, loading: true, error: null }));
    try {
      const overview = await listSkills();
      setPackages(overview.packages);
      setProposals(overview.proposals);
      setSkillsState({ loading: false, error: null });
    } catch (err) {
      setSkillsState({
        loading: false,
        error: err instanceof Error ? err.message : 'Failed to load distilled skill packages',
      });
    }
  }, []);

  // Initial load for header + Kanban/Handoffs
  useEffect(() => {
    void fetchHealthAndModes();
    void fetchPanes();
    void fetchBoards();
    void fetchHandoffs();
  }, [fetchHealthAndModes, fetchPanes, fetchBoards, fetchHandoffs]);

  useEffect(() => {
    void fetchTasks();
  }, [fetchTasks]);

  const hasExpiringDoneTask = tasks.some(
    (task) => task.status === 'done' && typeof task.expires_in_secs === 'number'
  );

  // Periodically refresh silently while any Done card displays an active TTL countdown.
  useEffect(() => {
    if (!activeBoardId || !hasExpiringDoneTask) return;
    const intervalId = setInterval(() => {
      void fetchTasks(true);
    }, 15_000);
    return () => {
      clearInterval(intervalId);
    };
  }, [activeBoardId, hasExpiringDoneTask, fetchTasks]);

  // Tab-driven loading so each view always displays fresh state when navigated to
  useEffect(() => {
    if (activeTab === 'memory') {
      void fetchMemories();
    } else if (activeTab === 'lessons') {
      void fetchLessonsAndRules();
    } else if (activeTab === 'distiller') {
      void fetchSkills();
    }
  }, [activeTab, fetchMemories, fetchLessonsAndRules, fetchSkills]);

  // WebSocket live event auto-refresh
  useEffect(() => {
    return connectAssistantWs(
      () => {
        void fetchHealthAndModes();
        void fetchPanes();
        void fetchBoards();
        void fetchTasks(true);
        void fetchHandoffs();
        if (activeTabRef.current === 'memory') void fetchMemories();
        if (activeTabRef.current === 'lessons') void fetchLessonsAndRules();
        if (activeTabRef.current === 'distiller') void fetchSkills();
      },
      (status) => setWsStatus(status)
    );
  }, [
    fetchHealthAndModes,
    fetchPanes,
    fetchBoards,
    fetchTasks,
    fetchHandoffs,
    fetchMemories,
    fetchLessonsAndRules,
    fetchSkills,
  ]);

  const handleToggleMode = async (modeKey: 'ea' | 'tpm') => {
    const nextModes = {
      ea: modeKey === 'ea' ? !modesStatus.modes.ea : modesStatus.modes.ea,
      tpm: modeKey === 'tpm' ? !modesStatus.modes.tpm : modesStatus.modes.tpm,
    };
    setModesUpdating(true);
    setModesError(null);
    try {
      const updated = await updateModes(nextModes);
      setModesStatus(updated);
      setModesLoaded(true);
      setBanner({
        tone: 'info',
        message: `${modeKey.toUpperCase()} Mode ${updated.modes[modeKey] ? 'enabled' : 'disabled'}.`,
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to update assistant mode';
      setModesError(message);
      setBanner({ tone: 'error', message });
    } finally {
      setModesUpdating(false);
    }
  };

  const handleCreateBoard = async (input: CreateBoardInput) => {
    const created = await createBoard(input);
    setBoards((prev) => [...prev, created]);
    setActiveBoardId(created.id);
    setBanner({ tone: 'success', message: `Created board "${created.name}".` });
  };

  const handleCreateTask = async (input: CreateTaskInput) => {
    const created = await createTask(input);
    setTasks((prev) => [...prev, created]);
    setBanner({ tone: 'success', message: `Created task "${created.title}".` });
  };

  const handleMoveTask = async (taskId: string, newStatus: TaskStatus) => {
    const existing = tasks.find((t) => t.id === taskId);
    if (!existing || existing.status === newStatus) return;

    setTasks((prev) => prev.map((t) => (t.id === taskId ? { ...t, status: newStatus } : t)));
    try {
      const updated = await updateTask(taskId, { status: newStatus });
      setTasks((prev) => prev.map((t) => (t.id === taskId ? updated : t)));
    } catch (err) {
      setTasks((prev) => prev.map((t) => (t.id === taskId ? existing : t)));
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to move task.',
      });
    }
  };

  const handleSaveTask = async (taskId: string, patch: UpdateTaskInput) => {
    const updated = await updateTask(taskId, patch);
    setTasks((prev) => prev.map((t) => (t.id === taskId ? updated : t)));
    setBanner({ tone: 'success', message: `Saved "${updated.title}".` });
  };

  const handleDeleteTask = async (taskId: string) => {
    await deleteTask(taskId);
    setTasks((prev) => prev.filter((t) => t.id !== taskId));
    setBanner({ tone: 'info', message: 'Task deleted.' });
  };

  const handleSyncBoard = async () => {
    if (!activeBoardId) return;
    setSyncingBoard(true);
    try {
      const result = await syncBoard(activeBoardId);
      if (result.unconfigured) {
        setBanner({ tone: 'warning', message: result.message });
      } else if (!result.ok) {
        setBanner({ tone: 'error', message: result.message });
      } else {
        setBanner({ tone: 'success', message: result.message });
        await fetchTasks();
      }
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'GitHub sync failed.',
      });
    } finally {
      setSyncingBoard(false);
    }
  };

  const handleImportTodoPlan = useCallback(async () => {
    if (!activeBoardId) return;
    setImportingTodoPlan(true);
    try {
      const result = await importTodoPlan(activeBoardId);
      if (result.unconfigured) {
        setBanner({ tone: 'warning', message: result.message });
      } else if (!result.ok) {
        setBanner({ tone: 'error', message: result.message });
      } else {
        setBanner({ tone: 'success', message: result.message });
        await fetchTasks(true);
      }
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : '.TODO / .PLAN import failed.',
      });
    } finally {
      setImportingTodoPlan(false);
    }
  }, [activeBoardId, fetchTasks]);

  const handleCreateHandoff = async (input: CreateHandoffInput) => {
    const created = await createHandoff(input);
    setHandoffs((prev) => [created, ...prev]);
    setBanner({ tone: 'success', message: `Dropped handoff package "${created.title}".` });
  };

  const handleClaimHandoff = async (id: string, claimedBy = 'claude') => {
    try {
      const updated = await claimHandoff(id, claimedBy);
      setHandoffs((prev) => prev.map((h) => (h.id === id ? updated : h)));
      setBanner({ tone: 'info', message: `Claimed handoff "${updated.title}".` });
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to claim handoff.',
      });
    }
  };

  const handleAckHandoff = async (id: string) => {
    try {
      const updated = await ackHandoff(id, { action: 'ack' });
      setHandoffs((prev) => prev.map((h) => (h.id === id ? updated : h)));
      setBanner({ tone: 'success', message: `Acknowledged handoff "${updated.title}".` });
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to acknowledge handoff.',
      });
    }
  };

  const handleSearchMemories = async (q: string, scope: ScopeLevel | '' = memoryScopeFilter) => {
    setMemoryQuery(q);
    setMemoryScopeFilter(scope);
    await fetchMemories({ q, scope });
  };

  const handleCreateMemory = async (input: CreateMemoryInput) => {
    const created = await createMemory(input);
    setMemories((prev) => [created, ...prev]);
    setBanner({ tone: 'success', message: `Saved ${input.kind} "${created.title}".` });
  };

  const handleCreateLesson = async (input: CreateLessonInput) => {
    const created = await createLesson(input);
    setLessons((prev) => [created, ...prev]);
    setBanner({ tone: 'success', message: `Recorded team lesson "${created.title}".` });
  };

  const handleCreateRule = async (input: CreateRuleInput) => {
    const created = await createRule(input);
    setRules((prev) => [created, ...prev]);
    setBanner({ tone: 'success', message: `Created guardrail rule "${created.code}".` });
  };

  const handleApproveSkill = async (id: string) => {
    try {
      const updated = await approveSkill(id);
      setPackages((prev) => prev.map((p) => (p.id === id ? updated : p)));
      setBanner({
        tone: 'success',
        message: `Approved & wrote skill package "${updated.name}" (${updated.slug}).`,
      });
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to approve skill package.',
      });
    }
  };

  const handleDismissSkill = async (id: string, isProposal = false) => {
    try {
      const ok = await dismissSkill(id);
      if (ok) {
        if (isProposal) {
          setProposals((prev) => prev.filter((p) => p.id !== id));
        } else {
          setPackages((prev) => prev.filter((p) => p.id !== id));
        }
        setBanner({ tone: 'info', message: 'Candidate dismissed.' });
      }
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to dismiss candidate.',
      });
    }
  };

  const handlePromoteProposal = async (proposal: RuleProposal) => {
    try {
      const created = await createRule({
        code: proposal.proposed_rule_code,
        title: proposal.title,
        description: proposal.rationale,
        pattern_glob: proposal.proposed_pattern_glob,
        match_expression: proposal.proposed_match_expression,
        severity: proposal.severity ?? 'warning',
        scope: 'team',
        blocking: true,
      });
      setRules((prev) => [created, ...prev]);
      setProposals((prev) =>
        prev.map((p) => (p.id === proposal.id ? { ...p, status: 'applied' } : p))
      );
      setBanner({
        tone: 'success',
        message: `Promoted proposal "${proposal.proposed_rule_code}" to active guardrail rules.`,
      });
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Failed to promote rule proposal.',
      });
    }
  };

  const handleRunDistillation = async () => {
    setDistilling(true);
    try {
      const result = await runDistillation();
      setLastDistillRun(result);
      if (result.candidate_packages.length > 0) {
        setPackages((prev) => {
          const existingIds = new Set(prev.map((p) => p.id));
          const incoming = result.candidate_packages.filter((p) => !existingIds.has(p.id));
          return [...incoming, ...prev];
        });
      }
      if (result.rule_proposals.length > 0) {
        setProposals((prev) => {
          const existingIds = new Set(prev.map((p) => p.id));
          const incoming = result.rule_proposals.filter((p) => !existingIds.has(p.id));
          return [...incoming, ...prev];
        });
      }
      setBanner({
        tone: 'success',
        message: `Distillation examined ${result.examined_events} events: ${result.candidate_packages.length} skill package(s), ${result.rule_proposals.length} rule proposal(s).`,
      });
    } catch (err) {
      setBanner({
        tone: 'error',
        message: err instanceof Error ? err.message : 'Distillation run failed.',
      });
    } finally {
      setDistilling(false);
    }
  };

  return {
    health,
    healthError,
    modesStatus,
    modesLoaded,
    modesUpdating,
    modesError,
    wsStatus,
    banner,
    setBanner,
    panes,
    panesState,
    boards,
    boardsState,
    activeBoardId,
    setActiveBoardId,
    assigneeFilter,
    setAssigneeFilter,
    tasks,
    tasksState,
    syncingBoard,
    importingTodoPlan,
    handoffs,
    handoffsState,
    memories,
    memoryEdges,
    memoriesState,
    memoryQuery,
    memoryScopeFilter,
    lessons,
    lessonsState,
    rules,
    docWatches,
    rulesState,
    packages,
    proposals,
    skillsState,
    distilling,
    lastDistillRun,
    refreshHealthAndModes: fetchHealthAndModes,
    refreshPanes: fetchPanes,
    refreshBoards: fetchBoards,
    refreshTasks: fetchTasks,
    refreshHandoffs: fetchHandoffs,
    refreshMemories: fetchMemories,
    refreshLessonsAndRules: fetchLessonsAndRules,
    refreshSkills: fetchSkills,
    handleToggleMode,
    handleCreateBoard,
    handleCreateTask,
    handleMoveTask,
    handleSaveTask,
    handleDeleteTask,
    handleSyncBoard,
    handleImportTodoPlan,
    handleCreateHandoff,
    handleClaimHandoff,
    handleAckHandoff,
    handleSearchMemories,
    handleCreateMemory,
    handleCreateLesson,
    handleCreateRule,
    handleApproveSkill,
    handleDismissSkill,
    handlePromoteProposal,
    handleRunDistillation,
  };
}
