import { useMemo, useState } from 'react';
import {
  AlertOctagon,
  BookOpenCheck,
  CheckCircle2,
  Eye,
  FileCode2,
  Plus,
  ShieldAlert,
  ShieldCheck,
  X,
} from 'lucide-react';
import type { SectionState } from '../hooks/useAssistantData';
import {
  formatTimestamp,
  resolveMemoryKind,
  resolveSeverityLabel,
  type CreateLessonInput,
  type CreateRuleInput,
  type DocWatch,
  type MemoryRecord,
  type RuleRecord,
  type ScopeLevel,
} from '../types';
import { ScopeBadge } from './ScopeBadge';

interface LessonsRulesViewProps {
  lessons: MemoryRecord[];
  lessonsState: SectionState;
  rules: RuleRecord[];
  docWatches: DocWatch[];
  rulesState: SectionState;
  onRetry: () => void;
  onCreateLesson: (input: CreateLessonInput) => Promise<void>;
  onCreateRule: (input: CreateRuleInput) => Promise<void>;
}

const LESSON_FILTERS: { id: string; label: string }[] = [
  { id: 'all', label: 'All Lessons' },
  { id: 'worked_well', label: 'Worked Well' },
  { id: 'anti_pattern', label: 'Anti-Pattern' },
  { id: 'debugging', label: 'Debugging' },
  { id: 'workflow', label: 'Workflow' },
];

/**
 * Renders the Team Lessons & Guardrails tab featuring shared team lessons
 * (Worked Well, Anti-Pattern, Debugging, Workflow), Architectural Rules, and Doc Watches.
 */
export function LessonsRulesView({
  lessons,
  lessonsState,
  rules,
  docWatches,
  rulesState,
  onRetry,
  onCreateLesson,
  onCreateRule,
}: LessonsRulesViewProps) {
  const [lessonFilter, setLessonFilter] = useState<string>('all');
  const [showLessonForm, setShowLessonForm] = useState(false);
  const [lessonTitle, setLessonTitle] = useState('');
  const [lessonKind, setLessonKind] = useState<CreateLessonInput['kind']>('worked_well');
  const [lessonScope, setLessonScope] = useState<ScopeLevel>('team');
  const [lessonContent, setLessonContent] = useState('');
  const [lessonTags, setLessonTags] = useState('');
  const [lessonFiles, setLessonFiles] = useState('');
  const [lessonSubmitting, setLessonSubmitting] = useState(false);
  const [lessonError, setLessonError] = useState<string | null>(null);

  const [showRuleForm, setShowRuleForm] = useState(false);
  const [ruleCode, setRuleCode] = useState('');
  const [ruleTitle, setRuleTitle] = useState('');
  const [ruleDescription, setRuleDescription] = useState('');
  const [ruleGlob, setRuleGlob] = useState('**/*.rs');
  const [ruleExpr, setRuleExpr] = useState('');
  const [ruleSeverity, setRuleSeverity] = useState('error');
  const [ruleScope, setRuleScope] = useState<ScopeLevel>('tenant');
  const [ruleBlocking, setRuleBlocking] = useState(true);
  const [ruleSubmitting, setRuleSubmitting] = useState(false);
  const [ruleError, setRuleError] = useState<string | null>(null);

  const filteredLessons = useMemo(() => {
    if (lessonFilter === 'all') return lessons;
    return lessons.filter((l) => resolveMemoryKind(l) === lessonFilter);
  }, [lessons, lessonFilter]);

  const staleWatchCount = useMemo(
    () => docWatches.filter((w) => Boolean(w.is_stale || w.dirty)).length,
    [docWatches]
  );

  const handleLessonSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!lessonTitle.trim() || !lessonContent.trim()) {
      setLessonError('Title and lesson content are required.');
      return;
    }
    setLessonSubmitting(true);
    setLessonError(null);
    try {
      await onCreateLesson({
        title: lessonTitle.trim(),
        content: lessonContent.trim(),
        kind: lessonKind,
        scope: lessonScope,
        tags: lessonTags
          .split(',')
          .map((t) => t.trim())
          .filter(Boolean),
        file_refs: lessonFiles
          .split(',')
          .map((f) => f.trim())
          .filter(Boolean),
      });
      setLessonTitle('');
      setLessonContent('');
      setLessonTags('');
      setLessonFiles('');
      setShowLessonForm(false);
    } catch (err) {
      setLessonError(err instanceof Error ? err.message : 'Failed to create team lesson.');
    } finally {
      setLessonSubmitting(false);
    }
  };

  const handleRuleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!ruleCode.trim() || !ruleTitle.trim() || !ruleExpr.trim()) {
      setRuleError('Rule code, title, and match expression are required.');
      return;
    }
    setRuleSubmitting(true);
    setRuleError(null);
    try {
      await onCreateRule({
        code: ruleCode.trim(),
        title: ruleTitle.trim(),
        description: ruleDescription.trim() || ruleTitle.trim(),
        pattern_glob: ruleGlob.trim() || '**/*',
        match_expression: ruleExpr.trim(),
        severity: ruleSeverity,
        scope: ruleScope,
        blocking: ruleBlocking,
      });
      setRuleCode('');
      setRuleTitle('');
      setRuleDescription('');
      setRuleExpr('');
      setShowRuleForm(false);
    } catch (err) {
      setRuleError(err instanceof Error ? err.message : 'Failed to create guardrail rule.');
    } finally {
      setRuleSubmitting(false);
    }
  };

  return (
    <div className="page-container">
      <div className="subtoolbar">
        <div className="subtoolbar-left">
          <div className="segmented-pills" role="group" aria-label="Team lesson category filter">
            {LESSON_FILTERS.map((f) => (
              <button
                key={f.id}
                type="button"
                className={`pill-btn ${lessonFilter === f.id ? 'active' : ''}`}
                onClick={() => setLessonFilter(f.id)}
              >
                {f.label}
              </button>
            ))}
          </div>
        </div>

        <div className="subtoolbar-right">
          <button
            type="button"
            className="btn"
            onClick={() => setShowRuleForm((prev) => !prev)}
          >
            <ShieldCheck size={14} aria-hidden="true" />
            <span>{showRuleForm ? 'Close Rule Form' : '+ Add Rule'}</span>
          </button>

          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setShowLessonForm((prev) => !prev)}
          >
            <Plus size={14} aria-hidden="true" />
            <span>{showLessonForm ? 'Close Lesson Form' : 'Record Team Lesson'}</span>
          </button>
        </div>
      </div>

      <div className="page-scroll">
        {showLessonForm && (
          <form className="inline-card-form" onSubmit={handleLessonSubmit} aria-label="Record Team Lesson">
            <div className="inline-card-form-header">
              <h3>Record Shared Team Lesson</h3>
              <button
                type="button"
                className="btn-ghost"
                onClick={() => setShowLessonForm(false)}
                aria-label="Close lesson form"
              >
                <X size={15} />
              </button>
            </div>

            {lessonError && (
              <div className="inline-alert error" role="alert">
                {lessonError}
              </div>
            )}

            <div className="field-row-3">
              <div className="field">
                <label htmlFor="lesson-kind">Category</label>
                <select
                  id="lesson-kind"
                  className="input"
                  value={lessonKind}
                  onChange={(e) => setLessonKind(e.target.value as CreateLessonInput['kind'])}
                >
                  <option value="worked_well">Worked Well</option>
                  <option value="anti_pattern">Anti-Pattern</option>
                  <option value="debugging">Debugging</option>
                  <option value="workflow">Workflow</option>
                  <option value="convention">Convention</option>
                  <option value="architecture">Architecture</option>
                  <option value="security">Security</option>
                </select>
              </div>

              <div className="field">
                <label htmlFor="lesson-scope">Scope</label>
                <select
                  id="lesson-scope"
                  className="input"
                  value={lessonScope}
                  onChange={(e) => setLessonScope(e.target.value as ScopeLevel)}
                >
                  <option value="team">Team</option>
                  <option value="tenant">Tenant</option>
                  <option value="workspace">Workspace</option>
                </select>
              </div>

              <div className="field">
                <label htmlFor="lesson-title">Title</label>
                <input
                  id="lesson-title"
                  className="input"
                  placeholder="e.g. Never mock unwrapped arrays for Rust DTO endpoints"
                  value={lessonTitle}
                  onChange={(e) => setLessonTitle(e.target.value)}
                  required
                />
              </div>
            </div>

            <div className="field">
              <label htmlFor="lesson-content">Lesson Summary</label>
              <textarea
                id="lesson-content"
                className="textarea"
                rows={3}
                placeholder="Actionable guidance, root cause, or anti-pattern warning..."
                value={lessonContent}
                onChange={(e) => setLessonContent(e.target.value)}
                required
              />
            </div>

            <div className="field-row">
              <div className="field">
                <label htmlFor="lesson-tags">Tags (comma-separated)</label>
                <input
                  id="lesson-tags"
                  className="input"
                  placeholder="dto, webui, testing"
                  value={lessonTags}
                  onChange={(e) => setLessonTags(e.target.value)}
                />
              </div>

              <div className="field">
                <label htmlFor="lesson-files">File Refs (comma-separated)</label>
                <input
                  id="lesson-files"
                  className="input"
                  placeholder="server/webui/src/api.ts"
                  value={lessonFiles}
                  onChange={(e) => setLessonFiles(e.target.value)}
                />
              </div>
            </div>

            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button type="button" className="btn" onClick={() => setShowLessonForm(false)}>
                Cancel
              </button>
              <button type="submit" className="btn btn-primary" disabled={lessonSubmitting}>
                {lessonSubmitting ? 'Saving...' : 'Save Lesson'}
              </button>
            </div>
          </form>
        )}

        {showRuleForm && (
          <form className="inline-card-form" onSubmit={handleRuleSubmit} aria-label="Add Architectural Rule">
            <div className="inline-card-form-header">
              <h3>Add Architectural Guardrail Rule</h3>
              <button
                type="button"
                className="btn-ghost"
                onClick={() => setShowRuleForm(false)}
                aria-label="Close rule form"
              >
                <X size={15} />
              </button>
            </div>

            {ruleError && (
              <div className="inline-alert error" role="alert">
                {ruleError}
              </div>
            )}

            <div className="field-row-3">
              <div className="field">
                <label htmlFor="rule-code">Rule Code</label>
                <input
                  id="rule-code"
                  className="input mono"
                  placeholder="SEC-NO-OPENSSL"
                  value={ruleCode}
                  onChange={(e) => setRuleCode(e.target.value)}
                  required
                />
              </div>

              <div className="field">
                <label htmlFor="rule-title">Title</label>
                <input
                  id="rule-title"
                  className="input"
                  placeholder="Forbid openssl-sys; require rustls aws-lc-rs"
                  value={ruleTitle}
                  onChange={(e) => setRuleTitle(e.target.value)}
                  required
                />
              </div>

              <div className="field">
                <label htmlFor="rule-glob">Pattern Glob</label>
                <input
                  id="rule-glob"
                  className="input mono"
                  value={ruleGlob}
                  onChange={(e) => setRuleGlob(e.target.value)}
                />
              </div>
            </div>

            <div className="field-row-3">
              <div className="field">
                <label htmlFor="rule-expr">Match Expression</label>
                <input
                  id="rule-expr"
                  className="input mono"
                  placeholder="openssl|native-tls"
                  value={ruleExpr}
                  onChange={(e) => setRuleExpr(e.target.value)}
                  required
                />
              </div>

              <div className="field">
                <label htmlFor="rule-severity">Severity</label>
                <select
                  id="rule-severity"
                  className="input"
                  value={ruleSeverity}
                  onChange={(e) => setRuleSeverity(e.target.value)}
                >
                  <option value="hint">Hint</option>
                  <option value="info">Info</option>
                  <option value="warning">Warning</option>
                  <option value="error">Error</option>
                  <option value="critical">Critical</option>
                </select>
              </div>

              <div className="field">
                <label htmlFor="rule-scope">Scope</label>
                <select
                  id="rule-scope"
                  className="input"
                  value={ruleScope}
                  onChange={(e) => setRuleScope(e.target.value as ScopeLevel)}
                >
                  <option value="tenant">Tenant</option>
                  <option value="team">Team</option>
                  <option value="workspace">Workspace</option>
                  <option value="global">Global</option>
                </select>
              </div>
            </div>

            <div className="field">
              <label htmlFor="rule-description">Description</label>
              <input
                id="rule-description"
                className="input"
                placeholder="Rationale and remediation advice..."
                value={ruleDescription}
                onChange={(e) => setRuleDescription(e.target.value)}
              />
            </div>

            <div className="rule-form-footer">
              <label className="checkbox-label">
                <input
                  type="checkbox"
                  checked={ruleBlocking}
                  onChange={(e) => setRuleBlocking(e.target.checked)}
                />
                <span>Blocking guardrail (fails hook / pre-stop check)</span>
              </label>

              <div style={{ display: 'flex', gap: 8 }}>
                <button type="button" className="btn" onClick={() => setShowRuleForm(false)}>
                  Cancel
                </button>
                <button type="submit" className="btn btn-primary" disabled={ruleSubmitting}>
                  {ruleSubmitting ? 'Saving...' : 'Save Rule'}
                </button>
              </div>
            </div>
          </form>
        )}

        <section className="section-block" aria-label="Shared Team Lessons">
          <div className="section-header">
            <div className="section-title-group">
              <BookOpenCheck size={15} aria-hidden="true" />
              <h2>Shared Team Lessons</h2>
              <span className="column-count">{filteredLessons.length}</span>
            </div>
          </div>

          {lessonsState.error ? (
            <div className="inline-alert error" role="alert">
              <span>Failed to load team lessons: {lessonsState.error}</span>
              <button type="button" className="btn btn-sm" onClick={onRetry}>
                Retry
              </button>
            </div>
          ) : lessonsState.loading && lessons.length === 0 ? (
            <div className="column-empty">Loading shared team lessons...</div>
          ) : filteredLessons.length === 0 ? (
            <div className="column-empty">
              No team lessons in this category yet. Record what worked well or anti-patterns to share across harnesses.
            </div>
          ) : (
            <div className="card-grid">
              {filteredLessons.map((lesson) => {
                const kind = resolveMemoryKind(lesson);
                const tags = lesson.tags ?? [];
                const fileRefs = lesson.file_refs ?? [];
                return (
                  <article key={lesson.id} className={`entity-card lesson-kind-${kind}`}>
                    <div className="entity-card-head">
                      <div className="entity-badges">
                        <span className={`kind-badge kind-${kind}`}>{kind.replace('_', ' ')}</span>
                        <ScopeBadge scope={lesson.scope} scopeCode={lesson.scope_code} />
                      </div>
                      {typeof lesson.recall_count === 'number' && (
                        <span className="mono-chip">recalls: {lesson.recall_count}</span>
                      )}
                    </div>

                    <h3 className="entity-title">{lesson.title}</h3>
                    <p className="entity-body">{lesson.content}</p>

                    {(tags.length > 0 || fileRefs.length > 0) && (
                      <div className="touched-paths-list">
                        {tags.map((t) => (
                          <span key={t} className="tag-chip">
                            #{t}
                          </span>
                        ))}
                        {fileRefs.map((ref) => (
                          <span key={ref} className="path-chip" title={ref}>
                            <FileCode2 size={10} aria-hidden="true" />
                            <span>{ref}</span>
                          </span>
                        ))}
                      </div>
                    )}

                    <div className="entity-card-footer">
                      <span>team memory</span>
                      <span>{formatTimestamp(lesson.created_at, lesson.created_at_unix_ms)}</span>
                    </div>
                  </article>
                );
              })}
            </div>
          )}
        </section>

        <section className="section-block" aria-label="Architectural Rules">
          <div className="section-header">
            <div className="section-title-group">
              <ShieldCheck size={15} aria-hidden="true" />
              <h2>Architectural Rules</h2>
              <span className="column-count">{rules.length}</span>
            </div>
          </div>

          {rulesState.error ? (
            <div className="inline-alert error" role="alert">
              <span>Failed to load rules &amp; doc watches: {rulesState.error}</span>
              <button type="button" className="btn btn-sm" onClick={onRetry}>
                Retry
              </button>
            </div>
          ) : rulesState.loading && rules.length === 0 ? (
            <div className="column-empty">Loading architectural rules...</div>
          ) : rules.length === 0 ? (
            <div className="column-empty">
              No architectural rules configured yet. Click &ldquo;+ Add Rule&rdquo; to enforce repo guardrails.
            </div>
          ) : (
            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Code</th>
                    <th>Rule &amp; Match</th>
                    <th>Glob</th>
                    <th>Severity</th>
                    <th>Scope</th>
                    <th>Mode</th>
                  </tr>
                </thead>
                <tbody>
                  {rules.map((rule) => {
                    const sev = resolveSeverityLabel(rule.severity, rule.severity_code);
                    return (
                      <tr key={rule.id}>
                        <td>
                          <span className="mono-chip">{rule.code}</span>
                        </td>
                        <td>
                          <div className="table-cell-title">{rule.title}</div>
                          {rule.description && (
                            <div className="table-cell-sub">{rule.description}</div>
                          )}
                          <code className="table-code">{rule.match_expression}</code>
                        </td>
                        <td>
                          <span className="path-chip">{rule.pattern_glob}</span>
                        </td>
                        <td>
                          <span className={`severity-pill severity-${sev}`}>{sev}</span>
                        </td>
                        <td>
                          <ScopeBadge scope={rule.scope} scopeCode={rule.scope_code} />
                        </td>
                        <td>
                          <span className={`enforcement-pill ${rule.blocking ? 'blocking' : 'advisory'}`}>
                            {rule.blocking ? (
                              <>
                                <AlertOctagon size={11} aria-hidden="true" />
                                <span>Blocking</span>
                              </>
                            ) : (
                              <span>Advisory</span>
                            )}
                          </span>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <section className="section-block" aria-label="Doc Watches">
          <div className="section-header">
            <div className="section-title-group">
              <Eye size={15} aria-hidden="true" />
              <h2>Doc Watches</h2>
              <span className="column-count">{docWatches.length}</span>
              {staleWatchCount > 0 && (
                <span className="stale-count-pill">
                  <ShieldAlert size={11} aria-hidden="true" />
                  <span>{staleWatchCount} stale / dirty</span>
                </span>
              )}
            </div>
          </div>

          {rulesState.error ? (
            <div className="inline-alert error" role="alert">
              <span>Doc watches unavailable: {rulesState.error}</span>
            </div>
          ) : rulesState.loading && docWatches.length === 0 ? (
            <div className="column-empty">Checking documentation parity watches...</div>
          ) : docWatches.length === 0 ? (
            <div className="column-empty">
              No doc watches configured. Doc watches alert when watched code globs change without matching doc updates.
            </div>
          ) : (
            <div className="table-wrap">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Watch</th>
                    <th>Doc Path</th>
                    <th>Watched Globs</th>
                    <th>Parity Status</th>
                    <th>Last Verified</th>
                  </tr>
                </thead>
                <tbody>
                  {docWatches.map((watch) => {
                    const isDirty = Boolean(watch.is_stale || watch.dirty);
                    return (
                      <tr key={watch.id} className={isDirty ? 'row-dirty' : ''}>
                        <td>
                          <div className="table-cell-title">{watch.title}</div>
                          {watch.expected_section && (
                            <div className="table-cell-sub">Section: {watch.expected_section}</div>
                          )}
                        </td>
                        <td>
                          <span className="path-chip">{watch.doc_path}</span>
                        </td>
                        <td>
                          <div className="touched-paths-list">
                            {watch.watched_code_globs.map((g) => (
                              <span key={g} className="mono-chip">
                                {g}
                              </span>
                            ))}
                          </div>
                        </td>
                        <td>
                          <span className={`watch-status-pill ${isDirty ? 'stale' : 'clean'}`}>
                            {isDirty ? (
                              <>
                                <ShieldAlert size={12} aria-hidden="true" />
                                <span>Dirty / Stale</span>
                              </>
                            ) : (
                              <>
                                <CheckCircle2 size={12} aria-hidden="true" />
                                <span>Clean</span>
                              </>
                            )}
                          </span>
                        </td>
                        <td>
                          <span className="note-time">
                            {formatTimestamp(watch.last_verified, watch.last_verified_unix_ms)}
                          </span>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
