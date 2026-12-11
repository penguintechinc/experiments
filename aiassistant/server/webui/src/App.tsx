import { useMemo, useState } from 'react';
import { X } from 'lucide-react';
import { Header } from './components/Header';
import { KanbanBoardView } from './components/KanbanBoardView';
import { LessonsRulesView } from './components/LessonsRulesView';
import { MemoryGraphView } from './components/MemoryGraphView';
import { NewBoardModal } from './components/NewBoardModal';
import { NewTaskModal } from './components/NewTaskModal';
import { PaneRadarPopover } from './components/PaneRadarPopover';
import { SkillDistillerView } from './components/SkillDistillerView';
import { TaskDrawer } from './components/TaskDrawer';
import { useAssistantData } from './hooks/useAssistantData';
import {
  resolveHandoffStatus,
  resolvePackageStatus,
  resolveProposalStatus,
  type AppTab,
  type TaskStatus,
} from './types';

/**
 * Root application shell coordinating the top header bar, live Cross-Pane Radar,
 * 4 workspace tabs (Kanban & Handoffs, Memory & Graph, Team Lessons & Guardrails, Skill Distiller),
 * and task/board modals and detail drawer.
 */
export function App() {
  const [activeTab, setActiveTab] = useState<AppTab>('kanban');
  const [radarOpen, setRadarOpen] = useState(false);
  const [showNewBoard, setShowNewBoard] = useState(false);
  const [newTaskStatus, setNewTaskStatus] = useState<TaskStatus | null>(null);
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);

  const data = useAssistantData(activeTab);

  const selectedTask = useMemo(
    () => data.tasks.find((t) => t.id === selectedTaskId) ?? null,
    [data.tasks, selectedTaskId]
  );

  const openHandoffCount = useMemo(
    () =>
      data.handoffs.filter((h) => {
        const s = resolveHandoffStatus(h);
        return s !== 'acknowledged' && s !== 'acked' && s !== 'archived';
      }).length,
    [data.handoffs]
  );

  const distillPendingCount = useMemo(() => {
    const pkgCount = data.packages.filter((p) => resolvePackageStatus(p) === 'candidate').length;
    const propCount = data.proposals.filter((p) => resolveProposalStatus(p) === 'pending').length;
    return pkgCount + propCount;
  }, [data.packages, data.proposals]);

  return (
    <div className="app-shell">
      <Header
        activeTab={activeTab}
        onSelectTab={setActiveTab}
        modesStatus={data.modesStatus}
        modesUpdating={data.modesUpdating}
        onToggleMode={(mode) => void data.handleToggleMode(mode)}
        panes={data.panes}
        radarOpen={radarOpen}
        onToggleRadar={() => setRadarOpen((prev) => !prev)}
        wsStatus={data.wsStatus}
        health={data.health}
        healthError={data.healthError}
        handoffCount={openHandoffCount}
        distillPendingCount={distillPendingCount}
      />

      {radarOpen && (
        <PaneRadarPopover
          panes={data.panes}
          state={data.panesState}
          onRefresh={() => void data.refreshPanes()}
          onClose={() => setRadarOpen(false)}
        />
      )}

      {data.modesError && !data.banner && (
        <div className="status-banner warning" role="status">
          <span>Modes sync warning: {data.modesError}</span>
          <button
            type="button"
            className="btn-ghost"
            onClick={() => void data.refreshHealthAndModes()}
          >
            Retry
          </button>
        </div>
      )}

      {data.banner && (
        <div className={`status-banner ${data.banner.tone}`} role="status">
          <span>{data.banner.message}</span>
          <button
            type="button"
            className="btn-ghost"
            onClick={() => data.setBanner(null)}
            aria-label="Dismiss notification"
          >
            <X size={14} />
          </button>
        </div>
      )}

      <main className="app-main">
        {activeTab === 'kanban' && (
          <KanbanBoardView
            boards={data.boards}
            boardsState={data.boardsState}
            activeBoardId={data.activeBoardId}
            onSelectBoard={data.setActiveBoardId}
            onRetryBoards={() => void data.refreshBoards()}
            onOpenNewBoard={() => setShowNewBoard(true)}
            onOpenNewTask={(status) => setNewTaskStatus(status)}
            assigneeFilter={data.assigneeFilter}
            onAssigneeFilterChange={data.setAssigneeFilter}
            onSyncBoard={() => void data.handleSyncBoard()}
            syncingBoard={data.syncingBoard}
            onImportTodoPlan={() => void data.handleImportTodoPlan()}
            importingTodoPlan={data.importingTodoPlan}
            tasks={data.tasks}
            tasksState={data.tasksState}
            onRetryTasks={() => void data.refreshTasks()}
            onSelectTask={(task) => setSelectedTaskId(task.id)}
            onMoveTask={(taskId, status) => void data.handleMoveTask(taskId, status)}
            handoffs={data.handoffs}
            handoffsState={data.handoffsState}
            onRetryHandoffs={() => void data.refreshHandoffs()}
            onCreateHandoff={data.handleCreateHandoff}
            onClaimHandoff={data.handleClaimHandoff}
            onAckHandoff={data.handleAckHandoff}
          />
        )}

        {activeTab === 'memory' && (
          <MemoryGraphView
            memories={data.memories}
            edges={data.memoryEdges}
            state={data.memoriesState}
            query={data.memoryQuery}
            scopeFilter={data.memoryScopeFilter}
            onSearch={data.handleSearchMemories}
            onRetry={() => void data.refreshMemories()}
            onCreateMemory={data.handleCreateMemory}
          />
        )}

        {activeTab === 'lessons' && (
          <LessonsRulesView
            lessons={data.lessons}
            lessonsState={data.lessonsState}
            rules={data.rules}
            docWatches={data.docWatches}
            rulesState={data.rulesState}
            onRetry={() => void data.refreshLessonsAndRules()}
            onCreateLesson={data.handleCreateLesson}
            onCreateRule={data.handleCreateRule}
          />
        )}

        {activeTab === 'distiller' && (
          <SkillDistillerView
            packages={data.packages}
            proposals={data.proposals}
            state={data.skillsState}
            distilling={data.distilling}
            lastDistillRun={data.lastDistillRun}
            onRetry={() => void data.refreshSkills()}
            onRunDistillation={data.handleRunDistillation}
            onApproveSkill={data.handleApproveSkill}
            onDismissSkill={data.handleDismissSkill}
            onPromoteProposal={data.handlePromoteProposal}
          />
        )}
      </main>

      {showNewBoard && (
        <NewBoardModal
          onClose={() => setShowNewBoard(false)}
          onCreate={data.handleCreateBoard}
        />
      )}

      {newTaskStatus && data.activeBoardId && (
        <NewTaskModal
          boardId={data.activeBoardId}
          initialStatus={newTaskStatus}
          onClose={() => setNewTaskStatus(null)}
          onCreate={data.handleCreateTask}
        />
      )}

      {selectedTask && (
        <TaskDrawer
          task={selectedTask}
          onClose={() => setSelectedTaskId(null)}
          onSave={data.handleSaveTask}
          onDelete={data.handleDeleteTask}
        />
      )}
    </div>
  );
}
