import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowRight,
  BrainCircuit,
  FileCode2,
  GitFork,
  Plus,
  Search,
  Sparkles,
  X,
} from 'lucide-react';
import type { SectionState } from '../hooks/useAssistantData';
import {
  formatTimestamp,
  resolveMemoryKind,
  type CreateMemoryInput,
  type MemoryEdge,
  type MemoryRecord,
  type ScopeLevel,
} from '../types';
import { ScopeBadge } from './ScopeBadge';

interface MemoryGraphViewProps {
  memories: MemoryRecord[];
  edges: MemoryEdge[];
  state: SectionState;
  query: string;
  scopeFilter: ScopeLevel | '';
  onSearch: (q: string, scope: ScopeLevel | '') => Promise<void>;
  onRetry: () => void;
  onCreateMemory: (input: CreateMemoryInput) => Promise<void>;
}

type MemoryFilterTab = 'all' | 'preference' | 'fact' | 'relationship';

/**
 * Renders the Memory & Graph tab with filterable Preferences, Facts,
 * Entities & Relationships graph edges, /api/v1/memories?q= search, and inline creation.
 */
export function MemoryGraphView({
  memories,
  edges,
  state,
  query,
  scopeFilter,
  onSearch,
  onRetry,
  onCreateMemory,
}: MemoryGraphViewProps) {
  const [filterTab, setFilterTab] = useState<MemoryFilterTab>('all');
  const [localQuery, setLocalQuery] = useState(query);
  const [localScope, setLocalScope] = useState<ScopeLevel | ''>(scopeFilter);
  const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const [showCreateForm, setShowCreateForm] = useState(false);
  const [newKind, setNewKind] = useState<'preference' | 'fact'>('preference');
  const [newScope, setNewScope] = useState<ScopeLevel>('user');
  const [newTitle, setNewTitle] = useState('');
  const [newContent, setNewContent] = useState('');
  const [newTags, setNewTags] = useState('');
  const [newFileRefs, setNewFileRefs] = useState('');
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  useEffect(() => {
    setLocalQuery(query);
  }, [query]);

  useEffect(() => {
    return () => {
      if (debounceRef.current) clearTimeout(debounceRef.current);
    };
  }, []);

  const handleQueryChange = (nextQ: string) => {
    setLocalQuery(nextQ);
    if (debounceRef.current) clearTimeout(debounceRef.current);
    debounceRef.current = setTimeout(() => {
      void onSearch(nextQ, localScope);
    }, 180);
  };

  const handleSearchSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (debounceRef.current) clearTimeout(debounceRef.current);
    void onSearch(localQuery, localScope);
  };

  const handleScopeChange = (nextScope: ScopeLevel | '') => {
    setLocalScope(nextScope);
    if (debounceRef.current) clearTimeout(debounceRef.current);
    void onSearch(localQuery, nextScope);
  };

  const classified = useMemo(() => {
    const prefs: MemoryRecord[] = [];
    const facts: MemoryRecord[] = [];
    for (const mem of memories) {
      const kind = resolveMemoryKind(mem);
      if (kind === 'preference') {
        prefs.push(mem);
      } else {
        facts.push(mem);
      }
    }
    return { prefs, facts };
  }, [memories]);

  const visibleMemories = useMemo(() => {
    if (filterTab === 'preference') return classified.prefs;
    if (filterTab === 'fact') return classified.facts;
    if (filterTab === 'relationship') return [];
    return memories;
  }, [filterTab, classified, memories]);

  const uniqueEntities = useMemo(() => {
    const names = new Set<string>();
    for (const edge of edges) {
      names.add(edge.source);
      names.add(edge.target);
    }
    return Array.from(names);
  }, [edges]);

  const handleCreateSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTitle.trim() || !newContent.trim()) {
      setCreateError('Title and content are required.');
      return;
    }
    setCreating(true);
    setCreateError(null);
    try {
      await onCreateMemory({
        title: newTitle.trim(),
        content: newContent.trim(),
        kind: newKind,
        scope: newScope,
        tags: newTags
          .split(',')
          .map((t) => t.trim())
          .filter(Boolean),
        file_refs: newFileRefs
          .split(',')
          .map((f) => f.trim())
          .filter(Boolean),
      });
      setNewTitle('');
      setNewContent('');
      setNewTags('');
      setNewFileRefs('');
      setShowCreateForm(false);
    } catch (err) {
      setCreateError(err instanceof Error ? err.message : 'Failed to save memory.');
    } finally {
      setCreating(false);
    }
  };

  return (
    <div className="page-container">
      <div className="subtoolbar">
        <div className="subtoolbar-left">
          <div className="segmented-pills" role="group" aria-label="Memory category filter">
            <button
              type="button"
              className={`pill-btn ${filterTab === 'all' ? 'active' : ''}`}
              onClick={() => setFilterTab('all')}
            >
              All ({memories.length})
            </button>
            <button
              type="button"
              className={`pill-btn ${filterTab === 'preference' ? 'active' : ''}`}
              onClick={() => setFilterTab('preference')}
            >
              Preferences ({classified.prefs.length})
            </button>
            <button
              type="button"
              className={`pill-btn ${filterTab === 'fact' ? 'active' : ''}`}
              onClick={() => setFilterTab('fact')}
            >
              Facts ({classified.facts.length})
            </button>
            <button
              type="button"
              className={`pill-btn ${filterTab === 'relationship' ? 'active' : ''}`}
              onClick={() => setFilterTab('relationship')}
            >
              Entities &amp; Relationships ({edges.length})
            </button>
          </div>

          <select
            aria-label="Filter memories by scope"
            className="select-control"
            style={{ minWidth: 135 }}
            value={localScope}
            onChange={(e) => handleScopeChange(e.target.value as ScopeLevel | '')}
          >
            <option value="">All scopes</option>
            <option value="user">User</option>
            <option value="team">Team</option>
            <option value="tenant">Tenant</option>
            <option value="workspace">Workspace</option>
            <option value="global">Global</option>
          </select>
        </div>

        <div className="subtoolbar-right">
          <form className="search-form" onSubmit={handleSearchSubmit}>
            <div className="search-input-wrap">
              <Search size={14} className="search-icon" aria-hidden="true" />
              <input
                aria-label="Search memories"
                className="input search-input"
                placeholder="Semantic / text search memories..."
                value={localQuery}
                onChange={(e) => handleQueryChange(e.target.value)}
              />
              {localQuery && (
                <button
                  type="button"
                  className="btn-ghost search-clear"
                  aria-label="Clear memory search"
                  onClick={() => {
                    setLocalQuery('');
                    void onSearch('', localScope);
                  }}
                >
                  <X size={13} />
                </button>
              )}
            </div>
            <button type="submit" className="btn">
              Search
            </button>
          </form>

          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setShowCreateForm((prev) => !prev)}
          >
            <Plus size={14} aria-hidden="true" />
            <span>{showCreateForm ? 'Close Form' : 'New Preference / Fact'}</span>
          </button>
        </div>
      </div>

      <div className="page-scroll">
        {showCreateForm && (
          <form className="inline-card-form" onSubmit={handleCreateSubmit} aria-label="Create Preference or Fact">
            <div className="inline-card-form-header">
              <h3>Create Preference / Fact</h3>
              <button
                type="button"
                className="btn-ghost"
                onClick={() => setShowCreateForm(false)}
                aria-label="Close memory form"
              >
                <X size={15} />
              </button>
            </div>

            {createError && (
              <div className="inline-alert error" role="alert">
                {createError}
              </div>
            )}

            <div className="field-row-3">
              <div className="field">
                <label htmlFor="memory-kind">Type</label>
                <select
                  id="memory-kind"
                  className="input"
                  value={newKind}
                  onChange={(e) => setNewKind(e.target.value as 'preference' | 'fact')}
                >
                  <option value="preference">Preference</option>
                  <option value="fact">Fact</option>
                </select>
              </div>

              <div className="field">
                <label htmlFor="memory-scope">Scope</label>
                <select
                  id="memory-scope"
                  className="input"
                  value={newScope}
                  onChange={(e) => setNewScope(e.target.value as ScopeLevel)}
                >
                  <option value="user">User</option>
                  <option value="team">Team</option>
                  <option value="tenant">Tenant</option>
                  <option value="workspace">Workspace</option>
                </select>
              </div>

              <div className="field">
                <label htmlFor="memory-title">Title</label>
                <input
                  id="memory-title"
                  className="input"
                  placeholder="e.g. Prefer rustls with aws-lc-rs"
                  value={newTitle}
                  onChange={(e) => setNewTitle(e.target.value)}
                  required
                />
              </div>
            </div>

            <div className="field">
              <label htmlFor="memory-content">Content</label>
              <textarea
                id="memory-content"
                className="textarea"
                rows={3}
                placeholder="Explicit user preference, convention, or architectural fact..."
                value={newContent}
                onChange={(e) => setNewContent(e.target.value)}
                required
              />
            </div>

            <div className="field-row">
              <div className="field">
                <label htmlFor="memory-tags">Tags (comma-separated)</label>
                <input
                  id="memory-tags"
                  className="input"
                  placeholder="tls, rust, security"
                  value={newTags}
                  onChange={(e) => setNewTags(e.target.value)}
                />
              </div>

              <div className="field">
                <label htmlFor="memory-file-refs">File Refs (comma-separated)</label>
                <input
                  id="memory-file-refs"
                  className="input"
                  placeholder="Cargo.toml, deny.toml"
                  value={newFileRefs}
                  onChange={(e) => setNewFileRefs(e.target.value)}
                />
              </div>
            </div>

            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button type="button" className="btn" onClick={() => setShowCreateForm(false)}>
                Cancel
              </button>
              <button type="submit" className="btn btn-primary" disabled={creating}>
                {creating ? 'Saving...' : 'Save Memory'}
              </button>
            </div>
          </form>
        )}

        {state.error ? (
          <div className="inline-alert error" role="alert">
            <span>Failed to load memories: {state.error}</span>
            <button type="button" className="btn btn-sm" onClick={onRetry}>
              Retry
            </button>
          </div>
        ) : state.loading && memories.length === 0 ? (
          <div className="empty-state">Loading memories and relationship graph...</div>
        ) : (
          <>
            {filterTab !== 'relationship' && (
              <section className="section-block" aria-label="Memory Records">
                <div className="section-header">
                  <div className="section-title-group">
                    <BrainCircuit size={15} aria-hidden="true" />
                    <h2>
                      {filterTab === 'preference'
                        ? 'Preferences'
                        : filterTab === 'fact'
                          ? 'Facts'
                          : 'Preferences & Facts'}
                    </h2>
                    <span className="column-count">{visibleMemories.length}</span>
                  </div>
                </div>

                {visibleMemories.length === 0 ? (
                  <div className="column-empty">
                    No matching memories found. Try clearing filters or adding a Preference / Fact above.
                  </div>
                ) : (
                  <div className="card-grid">
                    {visibleMemories.map((mem) => {
                      const kind = resolveMemoryKind(mem);
                      const tags = mem.tags ?? [];
                      const fileRefs = mem.file_refs ?? [];
                      return (
                        <article key={mem.id} className="entity-card">
                          <div className="entity-card-head">
                            <div className="entity-badges">
                              <span className={`kind-badge kind-${kind}`}>
                                <Sparkles size={10} aria-hidden="true" />
                                <span>{kind}</span>
                              </span>
                              <ScopeBadge scope={mem.scope} scopeCode={mem.scope_code} />
                            </div>
                            {typeof mem.recall_count === 'number' && (
                              <span className="mono-chip">recalls: {mem.recall_count}</span>
                            )}
                          </div>

                          <h3 className="entity-title">{mem.title}</h3>
                          <p className="entity-body">{mem.content}</p>

                          {(tags.length > 0 || fileRefs.length > 0) && (
                            <div className="touched-paths-list">
                              {tags.map((tag) => (
                                <span key={tag} className="tag-chip">
                                  #{tag}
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
                            <span>
                              {typeof mem.relevance_score === 'number'
                                ? `score ${mem.relevance_score.toFixed(2)}`
                                : mem.sanitized
                                  ? 'sanitized'
                                  : 'indexed'}
                            </span>
                            <span>{formatTimestamp(mem.created_at, mem.created_at_unix_ms)}</span>
                          </div>
                        </article>
                      );
                    })}
                  </div>
                )}
              </section>
            )}

            {(filterTab === 'all' || filterTab === 'relationship') && (
              <section className="section-block" aria-label="Entities and Relationships">
                <div className="section-header">
                  <div className="section-title-group">
                    <GitFork size={15} aria-hidden="true" />
                    <h2>Entities &amp; Relationships</h2>
                    <span className="column-count">{edges.length} edges</span>
                    {uniqueEntities.length > 0 && (
                      <span className="mono-chip">{uniqueEntities.length} entities</span>
                    )}
                  </div>
                </div>

                {edges.length === 0 ? (
                  <div className="column-empty">
                    No entity relationship edges recorded yet. Relationships extracted from memories and hooks appear here.
                  </div>
                ) : (
                  <div className="edges-list">
                    {edges.map((edge) => (
                      <article key={edge.id} className="edge-card">
                        <div className="edge-triple">
                          <span className="edge-node source">{edge.source}</span>
                          <span className="edge-relation">
                            <ArrowRight size={12} aria-hidden="true" />
                            <span>{edge.relation}</span>
                            <ArrowRight size={12} aria-hidden="true" />
                          </span>
                          <span className="edge-node target">{edge.target}</span>
                        </div>
                        <div className="edge-meta">
                          <ScopeBadge scope={edge.scope} scopeCode={edge.scope_code} />
                          {typeof edge.confidence === 'number' && (
                            <span className="mono-chip">
                              {Math.round(edge.confidence * 100)}% conf
                            </span>
                          )}
                        </div>
                      </article>
                    ))}
                  </div>
                )}
              </section>
            )}
          </>
        )}
      </div>
    </div>
  );
}
