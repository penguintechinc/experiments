import { useState } from 'react';
import {
  CheckCircle2,
  FileCode2,
  Play,
  ShieldCheck,
  Sparkles,
  Trash2,
} from 'lucide-react';
import type { SectionState } from '../hooks/useAssistantData';
import {
  formatTimestamp,
  resolvePackageStatus,
  resolveProposalStatus,
  resolveSeverityLabel,
  type DistillRunResult,
  type RuleProposal,
  type SkillPackage,
} from '../types';
import { ScopeBadge } from './ScopeBadge';

interface SkillDistillerViewProps {
  packages: SkillPackage[];
  proposals: RuleProposal[];
  state: SectionState;
  distilling: boolean;
  lastDistillRun: DistillRunResult | null;
  onRetry: () => void;
  onRunDistillation: () => Promise<void>;
  onApproveSkill: (id: string) => Promise<void>;
  onDismissSkill: (id: string, isProposal?: boolean) => Promise<void>;
  onPromoteProposal: (proposal: RuleProposal) => Promise<void>;
}

/**
 * Renders the Skill Distiller tab with a Run Distillation trigger,
 * SKILL.md preview cards, RuleProposal cards, and Approve & Write / Dismiss actions.
 */
export function SkillDistillerView({
  packages,
  proposals,
  state,
  distilling,
  lastDistillRun,
  onRetry,
  onRunDistillation,
  onApproveSkill,
  onDismissSkill,
  onPromoteProposal,
}: SkillDistillerViewProps) {
  const [busyId, setBusyId] = useState<string | null>(null);

  const withBusy = async (id: string, fn: () => Promise<void>) => {
    setBusyId(id);
    try {
      await fn();
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="page-container">
      <div className="subtoolbar">
        <div className="subtoolbar-left">
          <div className="section-title-group">
            <Sparkles size={15} aria-hidden="true" />
            <span className="toolbar-label">Skill &amp; Rule Distiller</span>
            <span className="column-count">{packages.length} packages</span>
            <span className="column-count">{proposals.length} proposals</span>
          </div>
        </div>

        <div className="subtoolbar-right">
          <button
            type="button"
            className="btn btn-primary"
            disabled={distilling}
            onClick={() => void onRunDistillation()}
          >
            <Play size={13} aria-hidden="true" />
            <span>{distilling ? 'Running Distillation...' : 'Run Distillation'}</span>
          </button>
        </div>
      </div>

      <div className="page-scroll">
        {lastDistillRun && (
          <section className="distill-summary-bar" aria-label="Latest Distillation Run Summary">
            <div className="distill-stat">
              <span className="distill-stat-label">Examined Events</span>
              <span className="distill-stat-value">{lastDistillRun.examined_events}</span>
            </div>
            <div className="distill-stat">
              <span className="distill-stat-label">Distilled Memories</span>
              <span className="distill-stat-value">{lastDistillRun.distilled_memories.length}</span>
            </div>
            <div className="distill-stat">
              <span className="distill-stat-label">Candidate Packages</span>
              <span className="distill-stat-value">{lastDistillRun.candidate_packages.length}</span>
            </div>
            <div className="distill-stat">
              <span className="distill-stat-label">Rule Proposals</span>
              <span className="distill-stat-value">{lastDistillRun.rule_proposals.length}</span>
            </div>
          </section>
        )}

        {state.error ? (
          <div className="inline-alert error" role="alert">
            <span>Failed to load skill distiller items: {state.error}</span>
            <button type="button" className="btn btn-sm" onClick={onRetry}>
              Retry
            </button>
          </div>
        ) : state.loading && packages.length === 0 && proposals.length === 0 ? (
          <div className="empty-state">Loading distilled skill packages and rule proposals...</div>
        ) : (
          <>
            <section className="section-block" aria-label="Candidate Skill Packages">
              <div className="section-header">
                <div className="section-title-group">
                  <Sparkles size={15} aria-hidden="true" />
                  <h2>Skill Packages (SKILL.md Preview)</h2>
                  <span className="column-count">{packages.length}</span>
                </div>
              </div>

              {packages.length === 0 ? (
                <div className="column-empty">
                  No candidate skill packages yet. Click &ldquo;Run Distillation&rdquo; to extract reusable skills from recent sessions.
                </div>
              ) : (
                <div className="distiller-grid">
                  {packages.map((pkg) => {
                    const pkgStatus = resolvePackageStatus(pkg);
                    const isPublished = pkgStatus === 'published';
                    const globs = pkg.trigger_globs ?? [];
                    const sourceCount = pkg.source_memory_ids?.length ?? 0;

                    return (
                      <article key={pkg.id} className={`distiller-card status-${pkgStatus}`}>
                        <div className="distiller-card-head">
                          <div className="entity-badges">
                            <span className={`pkg-status-pill status-${pkgStatus}`}>{pkgStatus}</span>
                            <ScopeBadge scope={pkg.scope} scopeCode={pkg.scope_code} />
                            <span className="mono-chip">v{pkg.version || '0.1.0'}</span>
                          </div>
                          <span className="mono-chip">{pkg.slug}</span>
                        </div>

                        <h3 className="entity-title">{pkg.name}</h3>
                        <p className="entity-body">{pkg.summary}</p>

                        {globs.length > 0 && (
                          <div className="touched-paths-list">
                            {globs.map((g) => (
                              <span key={g} className="path-chip">
                                <FileCode2 size={10} aria-hidden="true" />
                                <span>{g}</span>
                              </span>
                            ))}
                            {sourceCount > 0 && (
                              <span className="mono-chip">{sourceCount} source memories</span>
                            )}
                          </div>
                        )}

                        <div className="skill-md-box">
                          <div className="skill-md-box-head">
                            <span>SKILL.md</span>
                            <span>
                              {formatTimestamp(pkg.updated_at ?? pkg.created_at, pkg.updated_at_unix_ms ?? pkg.created_at_unix_ms)}
                            </span>
                          </div>
                          <pre className="skill-markdown-preview">
                            {pkg.instructions_markdown}
                          </pre>
                        </div>

                        <div className="distiller-card-actions">
                          <button
                            type="button"
                            className="btn btn-sm"
                            disabled={busyId === pkg.id}
                            onClick={() =>
                              void withBusy(pkg.id, () => onDismissSkill(pkg.id, false))
                            }
                          >
                            <Trash2 size={12} aria-hidden="true" />
                            <span>Dismiss</span>
                          </button>

                          <button
                            type="button"
                            className="btn btn-primary btn-sm"
                            disabled={busyId === pkg.id || isPublished}
                            onClick={() => void withBusy(pkg.id, () => onApproveSkill(pkg.id))}
                          >
                            <CheckCircle2 size={12} aria-hidden="true" />
                            <span>{isPublished ? 'Published' : 'Approve & Write'}</span>
                          </button>
                        </div>
                      </article>
                    );
                  })}
                </div>
              )}
            </section>

            <section className="section-block" aria-label="Candidate Rule Proposals">
              <div className="section-header">
                <div className="section-title-group">
                  <ShieldCheck size={15} aria-hidden="true" />
                  <h2>Rule Proposals</h2>
                  <span className="column-count">{proposals.length}</span>
                </div>
              </div>

              {proposals.length === 0 ? (
                <div className="column-empty">
                  No pending rule proposals. Repeated debugging or guardrail patterns surface here after distillation.
                </div>
              ) : (
                <div className="distiller-grid">
                  {proposals.map((proposal) => {
                    const propStatus = resolveProposalStatus(proposal);
                    const sev = resolveSeverityLabel(proposal.severity, proposal.severity_code);
                    const isApplied = propStatus === 'applied' || propStatus === 'approved';
                    const previewMarkdown =
                      proposal.instructions_markdown ??
                      `# ${proposal.proposed_rule_code}: ${proposal.title}\n\n- **Glob**: \`${proposal.proposed_pattern_glob}\`\n- **Match**: \`${proposal.proposed_match_expression}\`\n- **Severity**: \`${sev}\`\n\n${proposal.rationale}`;

                    return (
                      <article key={proposal.id} className={`distiller-card status-${propStatus}`}>
                        <div className="distiller-card-head">
                          <div className="entity-badges">
                            <span className={`pkg-status-pill status-${propStatus}`}>{propStatus}</span>
                            <span className={`severity-pill severity-${sev}`}>{sev}</span>
                            {typeof proposal.confidence === 'number' && (
                              <span className="mono-chip">
                                {Math.round(proposal.confidence * 100)}% conf
                              </span>
                            )}
                          </div>
                          <span className="mono-chip">{proposal.proposed_rule_code}</span>
                        </div>

                        <h3 className="entity-title">{proposal.title}</h3>
                        <p className="entity-body">{proposal.rationale}</p>

                        <div className="skill-md-box">
                          <div className="skill-md-box-head">
                            <span>Rule Proposal Spec</span>
                            <span>{proposal.proposed_pattern_glob}</span>
                          </div>
                          <pre className="skill-markdown-preview">{previewMarkdown}</pre>
                        </div>

                        <div className="distiller-card-actions">
                          <button
                            type="button"
                            className="btn btn-sm"
                            disabled={busyId === proposal.id}
                            onClick={() =>
                              void withBusy(proposal.id, () => onDismissSkill(proposal.id, true))
                            }
                          >
                            <Trash2 size={12} aria-hidden="true" />
                            <span>Dismiss</span>
                          </button>

                          <button
                            type="button"
                            className="btn btn-primary btn-sm"
                            disabled={busyId === proposal.id || isApplied}
                            onClick={() =>
                              void withBusy(proposal.id, () => onPromoteProposal(proposal))
                            }
                          >
                            <CheckCircle2 size={12} aria-hidden="true" />
                            <span>{isApplied ? 'Applied' : 'Approve & Write'}</span>
                          </button>
                        </div>
                      </article>
                    );
                  })}
                </div>
              )}
            </section>
          </>
        )}
      </div>
    </div>
  );
}
