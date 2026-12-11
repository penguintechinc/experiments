import {
  BrainCircuit,
  KanbanSquare,
  Lock,
  Radio,
  ShieldCheck,
  Sparkles,
} from 'lucide-react';
import type { WsStatus } from '../api';
import {
  normalizeAgentProvider,
  RADAR_HARNESSES,
  type AppTab,
  type HealthResponse,
  type ModesStatus,
  type PaneActivity,
} from '../types';

interface HeaderProps {
  activeTab: AppTab;
  onSelectTab: (tab: AppTab) => void;
  modesStatus: ModesStatus;
  modesUpdating: boolean;
  onToggleMode: (mode: 'ea' | 'tpm') => void;
  panes: PaneActivity[];
  radarOpen: boolean;
  onToggleRadar: () => void;
  wsStatus: WsStatus;
  health: HealthResponse | null;
  healthError: string | null;
  handoffCount: number;
  distillPendingCount: number;
}

const NAV_TABS: { id: AppTab; label: string; icon: typeof KanbanSquare }[] = [
  { id: 'kanban', label: 'Kanban & Handoffs', icon: KanbanSquare },
  { id: 'memory', label: 'Memory & Graph', icon: BrainCircuit },
  { id: 'lessons', label: 'Team Lessons & Guardrails', icon: ShieldCheck },
  { id: 'distiller', label: 'Skill Distiller', icon: Sparkles },
];

/**
 * Top control bar featuring EA/TPM mode switches, Scope/Auth badge,
 * Live Cross-Pane Radar indicator, WebSocket status, and primary tab navigation.
 */
export function Header({
  activeTab,
  onSelectTab,
  modesStatus,
  modesUpdating,
  onToggleMode,
  panes,
  radarOpen,
  onToggleRadar,
  wsStatus,
  health,
  healthError,
  handoffCount,
  distillPendingCount,
}: HeaderProps) {
  const authModeLower = (modesStatus.auth_mode || 'local').toLowerCase();
  const scopeAuthLabel =
    authModeLower === 'oidc'
      ? `OIDC: ${modesStatus.tenant || 'default'}`
      : 'Local';

  const activeHarnesses = Array.from(
    new Set(
      panes
        .map((p) => normalizeAgentProvider(p.harness ?? p.harness_kind))
        .filter((h) => RADAR_HARNESSES.includes(h))
    )
  );

  return (
    <header className="app-header">
      <div className="header-top-row">
        <div className="header-left">
          <div className="brand">
            <span className="brand-mark" aria-hidden="true">
              AA
            </span>
            <div className="brand-text">
              <span className="brand-title">Agentic Assistant</span>
              <span
                className={`health-pill ${healthError ? 'unhealthy' : health ? 'healthy' : 'checking'}`}
                title={
                  healthError
                    ? `Server unreachable: ${healthError}`
                    : `Server ${health?.status ?? 'checking'}${health?.version ? ` v${health.version}` : ''}`
                }
              >
                {healthError ? 'API offline' : health?.status === 'ok' ? 'API ok' : 'API...'}
              </span>
            </div>
          </div>

          <nav className="header-nav" role="tablist" aria-label="Workspace Views">
            {NAV_TABS.map((tab) => {
              const Icon = tab.icon;
              const isActive = activeTab === tab.id;
              const badgeCount =
                tab.id === 'kanban' && handoffCount > 0
                  ? handoffCount
                  : tab.id === 'distiller' && distillPendingCount > 0
                    ? distillPendingCount
                    : null;

              return (
                <button
                  key={tab.id}
                  type="button"
                  role="tab"
                  aria-selected={isActive}
                  className={`nav-tab ${isActive ? 'active' : ''}`}
                  onClick={() => onSelectTab(tab.id)}
                >
                  <Icon size={14} aria-hidden="true" />
                  <span>{tab.label}</span>
                  {badgeCount !== null && <span className="nav-tab-badge">{badgeCount}</span>}
                </button>
              );
            })}
          </nav>
        </div>

        <div className="header-right">
          <div className="mode-switches" aria-label="Assistant Modes">
            <button
              type="button"
              role="switch"
              aria-checked={modesStatus.modes.ea}
              aria-label="EA Mode"
              className={`mode-toggle ${modesStatus.modes.ea ? 'on' : 'off'}`}
              disabled={modesUpdating}
              onClick={() => onToggleMode('ea')}
              title="Toggle Executive Assistant mode (tasks, handoffs, cross-pane recall)"
            >
              <span className="mode-toggle-label">EA Mode</span>
              <span className="mode-toggle-track" aria-hidden="true">
                <span className="mode-toggle-thumb" />
              </span>
            </button>

            <button
              type="button"
              role="switch"
              aria-checked={modesStatus.modes.tpm}
              aria-label="TPM Mode"
              className={`mode-toggle ${modesStatus.modes.tpm ? 'on' : 'off'}`}
              disabled={modesUpdating}
              onClick={() => onToggleMode('tpm')}
              title="Toggle Technical Program Manager mode (rules, doc watches, distillation)"
            >
              <span className="mode-toggle-label">TPM Mode</span>
              <span className="mode-toggle-track" aria-hidden="true">
                <span className="mode-toggle-thumb" />
              </span>
            </button>
          </div>

          <span
            className={`auth-scope-badge ${authModeLower === 'oidc' ? 'oidc' : 'local'}`}
            data-testid="scope-auth-badge"
            title={`Auth mode: ${modesStatus.auth_mode} | Tenant: ${modesStatus.tenant} | Team: ${modesStatus.team}`}
          >
            <Lock size={11} aria-hidden="true" />
            <span>{scopeAuthLabel}</span>
            {modesStatus.team && modesStatus.team !== 'default' && (
              <span className="auth-team-chip">/{modesStatus.team}</span>
            )}
          </span>

          <button
            type="button"
            className={`radar-indicator ${radarOpen ? 'open' : ''} ${panes.length > 0 ? 'has-panes' : ''}`}
            onClick={onToggleRadar}
            aria-expanded={radarOpen}
            aria-label="Live Cross-Pane Radar"
            title="Inspect live coding agent panes (claude, codex, agy, opencode, orca)"
          >
            <Radio size={13} className={panes.length > 0 ? 'radar-icon-pulse' : ''} aria-hidden="true" />
            <span>Radar</span>
            <span className="radar-count">{panes.length}</span>
            {activeHarnesses.length > 0 && (
              <span className="radar-harness-dots" aria-label="Active pane harnesses">
                {activeHarnesses.map((h) => (
                  <span key={h} className={`radar-harness-pill agent-${h}`}>
                    {h}
                  </span>
                ))}
              </span>
            )}
          </button>

          <span
            className="ws-indicator"
            data-testid="ws-indicator"
            title={`Live WebSocket updates: ${wsStatus}`}
          >
            <span className={`ws-dot ${wsStatus}`} />
            <span>{wsStatus === 'connected' ? 'Live' : wsStatus}</span>
          </span>
        </div>
      </div>
    </header>
  );
}
