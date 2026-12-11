import { useState } from 'react';
import {
  AlertTriangle,
  ArrowRight,
  CheckCheck,
  FileCode2,
  Hand,
  PackagePlus,
  X,
} from 'lucide-react';
import type { SectionState } from '../hooks/useAssistantData';
import {
  AGENT_PROVIDERS,
  formatTimestamp,
  normalizeAgentProvider,
  resolveHandoffStatus,
  type CreateHandoffInput,
  type Handoff,
} from '../types';
import { AgentBadge } from './AgentBadge';

interface HandoffTrayProps {
  handoffs: Handoff[];
  state: SectionState;
  onRetry: () => void;
  onCreateHandoff: (input: CreateHandoffInput) => Promise<void>;
  onClaimHandoff: (id: string, claimedBy?: string) => Promise<void>;
  onAckHandoff: (id: string) => Promise<void>;
}

/**
 * Displays the Agent Handoff Packages tray with Drop Package creation,
 * Claim, and Ack actions across coding agent harnesses.
 */
export function HandoffTray({
  handoffs,
  state,
  onRetry,
  onCreateHandoff,
  onClaimHandoff,
  onAckHandoff,
}: HandoffTrayProps) {
  const [showDropForm, setShowDropForm] = useState(false);
  const [title, setTitle] = useState('');
  const [summary, setSummary] = useState('');
  const [fromHarness, setFromHarness] = useState('claude');
  const [toHarness, setToHarness] = useState('codex');
  const [toPaneId, setToPaneId] = useState('');
  const [openFilesRaw, setOpenFilesRaw] = useState('');
  const [nextStepsRaw, setNextStepsRaw] = useState('');
  const [blockersRaw, setBlockersRaw] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim() || !summary.trim()) {
      setFormError('Title and summary are required to drop a handoff package.');
      return;
    }
    setSubmitting(true);
    setFormError(null);
    try {
      const splitLines = (raw: string) =>
        raw
          .split(/\n|,/)
          .map((s) => s.trim())
          .filter(Boolean);

      await onCreateHandoff({
        title: title.trim(),
        summary: summary.trim(),
        from_harness: fromHarness,
        to_harness: toHarness,
        to_pane_id: toPaneId.trim() || undefined,
        open_files: splitLines(openFilesRaw),
        next_steps: nextStepsRaw
          .split('\n')
          .map((s) => s.trim())
          .filter(Boolean),
        blocker_notes: blockersRaw
          .split('\n')
          .map((s) => s.trim())
          .filter(Boolean),
      });
      setTitle('');
      setSummary('');
      setToPaneId('');
      setOpenFilesRaw('');
      setNextStepsRaw('');
      setBlockersRaw('');
      setShowDropForm(false);
    } catch (err) {
      setFormError(err instanceof Error ? err.message : 'Failed to drop handoff package.');
    } finally {
      setSubmitting(false);
    }
  };

  const handleAction = async (id: string, fn: () => Promise<void>) => {
    setBusyId(id);
    try {
      await fn();
    } finally {
      setBusyId(null);
    }
  };

  return (
    <aside className="handoff-tray" aria-label="Agent Handoff Packages">
      <div className="handoff-tray-header">
        <div className="handoff-tray-title">
          <h2>Agent Handoff Packages</h2>
          <span className="column-count">{handoffs.length}</span>
        </div>
        <button
          type="button"
          className="btn btn-primary btn-sm"
          onClick={() => setShowDropForm((prev) => !prev)}
        >
          {showDropForm ? <X size={13} aria-hidden="true" /> : <PackagePlus size={13} aria-hidden="true" />}
          <span>{showDropForm ? 'Close Form' : 'Drop Package'}</span>
        </button>
      </div>

      {showDropForm && (
        <form className="handoff-drop-form" onSubmit={handleSubmit}>
          {formError && (
            <div className="inline-alert error" role="alert">
              {formError}
            </div>
          )}

          <div className="field">
            <label htmlFor="handoff-title">Package Title</label>
            <input
              id="handoff-title"
              className="input"
              placeholder="e.g. Finish WebUI DTO tests and wire auth badge"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              required
            />
          </div>

          <div className="field-row-3">
            <div className="field">
              <label htmlFor="handoff-from">From Agent</label>
              <select
                id="handoff-from"
                className="input"
                value={fromHarness}
                onChange={(e) => setFromHarness(e.target.value)}
              >
                {AGENT_PROVIDERS.filter((a) => a !== 'unassigned').map((a) => (
                  <option key={a} value={a}>
                    {a}
                  </option>
                ))}
              </select>
            </div>

            <div className="field">
              <label htmlFor="handoff-to">To Agent</label>
              <select
                id="handoff-to"
                className="input"
                value={toHarness}
                onChange={(e) => setToHarness(e.target.value)}
              >
                {AGENT_PROVIDERS.filter((a) => a !== 'unassigned').map((a) => (
                  <option key={a} value={a}>
                    {a}
                  </option>
                ))}
              </select>
            </div>

            <div className="field">
              <label htmlFor="handoff-pane">Target Pane (optional)</label>
              <input
                id="handoff-pane"
                className="input"
                placeholder="pane-2"
                value={toPaneId}
                onChange={(e) => setToPaneId(e.target.value)}
              />
            </div>
          </div>

          <div className="field">
            <label htmlFor="handoff-summary">Context Summary</label>
            <textarea
              id="handoff-summary"
              className="textarea"
              rows={2}
              placeholder="State of work, key findings, and exact handoff context..."
              value={summary}
              onChange={(e) => setSummary(e.target.value)}
              required
            />
          </div>

          <div className="field">
            <label htmlFor="handoff-files">Open Files (comma-separated)</label>
            <input
              id="handoff-files"
              className="input"
              placeholder="server/webui/src/api.ts, server/webui/src/App.tsx"
              value={openFilesRaw}
              onChange={(e) => setOpenFilesRaw(e.target.value)}
            />
          </div>

          <div className="field-row">
            <div className="field">
              <label htmlFor="handoff-next">Next Steps (one per line)</label>
              <textarea
                id="handoff-next"
                className="textarea mono"
                rows={2}
                placeholder="Run npm test -- --run"
                value={nextStepsRaw}
                onChange={(e) => setNextStepsRaw(e.target.value)}
              />
            </div>

            <div className="field">
              <label htmlFor="handoff-blockers">Blocker Notes (one per line)</label>
              <textarea
                id="handoff-blockers"
                className="textarea mono"
                rows={2}
                placeholder="Waiting on OIDC config"
                value={blockersRaw}
                onChange={(e) => setBlockersRaw(e.target.value)}
              />
            </div>
          </div>

          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <button type="button" className="btn btn-sm" onClick={() => setShowDropForm(false)}>
              Cancel
            </button>
            <button type="submit" className="btn btn-primary btn-sm" disabled={submitting}>
              {submitting ? 'Dropping...' : 'Submit Package'}
            </button>
          </div>
        </form>
      )}

      <div className="handoff-list">
        {state.error ? (
          <div className="inline-alert error" role="alert">
            <span>{state.error}</span>
            <button type="button" className="btn btn-sm" onClick={onRetry}>
              Retry
            </button>
          </div>
        ) : state.loading && handoffs.length === 0 ? (
          <div className="column-empty">Loading handoff packages...</div>
        ) : handoffs.length === 0 ? (
          <div className="column-empty">
            No handoff packages dropped. Click &ldquo;Drop Package&rdquo; to pass context across panes.
          </div>
        ) : (
          handoffs.map((handoff) => {
            const status = resolveHandoffStatus(handoff);
            const fromAgent = normalizeAgentProvider(handoff.from_harness ?? handoff.from_pane_id);
            const toAgent = normalizeAgentProvider(handoff.to_harness ?? handoff.to_pane_id);
            const isAcked = status === 'acknowledged' || status === 'acked' || status === 'archived';
            const isClaimed = status === 'claimed';
            const openFiles = handoff.open_files ?? [];
            const nextSteps = handoff.next_steps ?? [];
            const blockers = handoff.blocker_notes ?? [];

            return (
              <article key={handoff.id} className={`handoff-card status-${status}`}>
                <div className="handoff-card-head">
                  <div className="handoff-route">
                    <AgentBadge provider={fromAgent} />
                    <ArrowRight size={12} className="muted-icon" aria-hidden="true" />
                    <AgentBadge provider={toAgent} />
                    {handoff.to_pane_id && (
                      <span className="mono-chip">{handoff.to_pane_id}</span>
                    )}
                  </div>
                  <span className={`handoff-status-pill status-${status}`}>{status}</span>
                </div>

                <h3 className="handoff-title">{handoff.title}</h3>
                <p className="handoff-summary">{handoff.summary}</p>

                {openFiles.length > 0 && (
                  <div className="touched-paths-list">
                    {openFiles.map((f) => (
                      <span key={f} className="path-chip" title={f}>
                        <FileCode2 size={10} aria-hidden="true" />
                        <span>{f}</span>
                      </span>
                    ))}
                  </div>
                )}

                {nextSteps.length > 0 && (
                  <ul className="handoff-steps">
                    {nextSteps.map((step, idx) => (
                      <li key={idx}>{step}</li>
                    ))}
                  </ul>
                )}

                {blockers.length > 0 && (
                  <div className="handoff-blockers">
                    {blockers.map((b, idx) => (
                      <span key={idx} className="blocker-chip">
                        <AlertTriangle size={11} aria-hidden="true" />
                        <span>{b}</span>
                      </span>
                    ))}
                  </div>
                )}

                <div className="handoff-card-footer">
                  <span className="note-time">
                    {formatTimestamp(handoff.created_at, handoff.created_at_unix_ms)}
                  </span>

                  <div className="handoff-actions">
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={busyId === handoff.id || isClaimed || isAcked}
                      onClick={() =>
                        void handleAction(handoff.id, () =>
                          onClaimHandoff(handoff.id, toAgent !== 'unassigned' ? toAgent : 'claude')
                        )
                      }
                    >
                      <Hand size={12} aria-hidden="true" />
                      <span>{isClaimed ? 'Claimed' : 'Claim'}</span>
                    </button>
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={busyId === handoff.id || isAcked}
                      onClick={() =>
                        void handleAction(handoff.id, () => onAckHandoff(handoff.id))
                      }
                    >
                      <CheckCheck size={12} aria-hidden="true" />
                      <span>{isAcked ? 'Acked' : 'Ack'}</span>
                    </button>
                  </div>
                </div>
              </article>
            );
          })
        )}
      </div>
    </aside>
  );
}
