import { Activity, FileCode2, GitBranch, Radio, RefreshCw, X } from 'lucide-react';
import type { SectionState } from '../hooks/useAssistantData';
import { formatTimestamp, normalizeAgentProvider, type PaneActivity } from '../types';
import { AgentBadge } from './AgentBadge';

interface PaneRadarPopoverProps {
  panes: PaneActivity[];
  state: SectionState;
  onRefresh: () => void;
  onClose: () => void;
}

/**
 * Displays the expandable Live Orca Cross-Pane Situational Radar strip with
 * active harness panes, branches, active files, and touched paths.
 */
export function PaneRadarPopover({
  panes,
  state,
  onRefresh,
  onClose,
}: PaneRadarPopoverProps) {
  return (
    <section className="radar-panel" aria-label="Live Cross-Pane Situational Radar">
      <div className="radar-panel-header">
        <div className="radar-panel-title">
          <Radio size={14} className="radar-icon-pulse" aria-hidden="true" />
          <h3>Live Cross-Pane Situational Radar</h3>
          <span className="column-count">{panes.length} active</span>
        </div>
        <div className="radar-panel-actions">
          <button
            type="button"
            className="btn btn-sm"
            onClick={onRefresh}
            disabled={state.loading}
          >
            <RefreshCw size={12} aria-hidden="true" />
            <span>Refresh</span>
          </button>
          <button
            type="button"
            className="btn-ghost"
            onClick={onClose}
            aria-label="Close pane radar"
          >
            <X size={15} />
          </button>
        </div>
      </div>

      {state.error ? (
        <div className="inline-alert error" role="alert">
          <span>Failed to load active panes: {state.error}</span>
          <button type="button" className="btn btn-sm" onClick={onRefresh}>
            Retry
          </button>
        </div>
      ) : state.loading && panes.length === 0 ? (
        <div className="radar-empty">Scanning active panes...</div>
      ) : panes.length === 0 ? (
        <div className="radar-empty">
          No active coding panes reported yet. Wrapper hooks in claude, codex, agy, opencode, or orca will appear here live.
        </div>
      ) : (
        <div className="radar-grid">
          {panes.map((pane) => {
            const harness = pane.harness || normalizeAgentProvider(pane.harness_kind);
            const touched = pane.touched_paths ?? [];
            return (
              <article key={pane.id || pane.pane_id} className="radar-card">
                <div className="radar-card-top">
                  <div className="radar-card-identity">
                    <AgentBadge provider={harness} />
                    <span className="mono-chip" title={pane.session_id}>
                      pane:{pane.pane_id}
                    </span>
                  </div>
                  {pane.tool_name && (
                    <span className="note-kind-pill">
                      <Activity size={10} aria-hidden="true" /> {pane.tool_name}
                    </span>
                  )}
                </div>

                <p className="radar-summary">{pane.summary || pane.activity_kind || 'Active session'}</p>

                <div className="radar-meta">
                  {pane.git_branch && (
                    <span className="task-branch" title={pane.git_branch}>
                      <GitBranch size={11} aria-hidden="true" />
                      <span>{pane.git_branch}</span>
                    </span>
                  )}
                  {pane.active_file_path && (
                    <span className="path-chip" title={pane.active_file_path}>
                      <FileCode2 size={11} aria-hidden="true" />
                      <span>{pane.active_file_path}</span>
                    </span>
                  )}
                </div>

                {touched.length > 0 && (
                  <div className="touched-paths-list" aria-label="Touched paths">
                    {touched.slice(0, 4).map((p) => (
                      <span key={p} className="path-chip muted" title={p}>
                        {p}
                      </span>
                    ))}
                    {touched.length > 4 && (
                      <span className="path-chip muted">+{touched.length - 4} more</span>
                    )}
                  </div>
                )}

                <div className="radar-card-footer">
                  <span>{pane.activity_kind ?? 'hook_event'}</span>
                  <span>{formatTimestamp(pane.occurred_at, pane.occurred_at_unix_ms)}</span>
                </div>
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}
