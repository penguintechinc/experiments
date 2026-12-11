import { useEffect, useState } from 'react';
import { X } from 'lucide-react';
import type { CreateBoardInput } from '../types';

interface NewBoardModalProps {
  onClose: () => void;
  onCreate: (input: CreateBoardInput) => Promise<void>;
}

/**
 * Modal dialog for creating a new Kanban board with optional GitHub Projects v2 link.
 */
export function NewBoardModal({ onClose, onCreate }: NewBoardModalProps) {
  const [name, setName] = useState('');
  const [repo, setRepo] = useState('');
  const [ghOrg, setGhOrg] = useState('');
  const [ghProjectNumber, setGhProjectNumber] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [onClose]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) {
      setError('Board name is required.');
      return;
    }

    const parsedProject = ghProjectNumber.trim() ? Number(ghProjectNumber.trim()) : undefined;
    if (ghProjectNumber.trim() && (!Number.isInteger(parsedProject) || (parsedProject ?? 0) <= 0)) {
      setError('GitHub Project number must be a positive integer.');
      return;
    }

    setSubmitting(true);
    setError(null);
    try {
      await onCreate({
        name: name.trim(),
        repo: repo.trim() || undefined,
        gh_org: ghOrg.trim() || undefined,
        gh_project_number: parsedProject,
      });
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create board.');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="overlay-backdrop" role="dialog" aria-modal="true" aria-label="Create Board">
      <div className="modal-card">
        <div className="modal-header">
          <h2>New Board</h2>
          <button type="button" className="btn-ghost" onClick={onClose} aria-label="Close modal">
            <X size={16} />
          </button>
        </div>

        <form onSubmit={handleSubmit}>
          <div className="modal-body">
            {error && (
              <div className="status-banner error" style={{ borderRadius: 6 }}>
                {error}
              </div>
            )}

            <div className="field">
              <label htmlFor="board-name">Board Name</label>
              <input
                id="board-name"
                className="input"
                placeholder="e.g. Agentic Assistant v0.1"
                value={name}
                onChange={(e) => setName(e.target.value)}
                autoFocus
                required
              />
            </div>

            <div className="field">
              <label htmlFor="board-repo">Repository (optional)</label>
              <input
                id="board-repo"
                className="input"
                placeholder="e.g. penguintechinc/agentic-assistant"
                value={repo}
                onChange={(e) => setRepo(e.target.value)}
              />
            </div>

            <div className="field-row">
              <div className="field">
                <label htmlFor="board-gh-org">GitHub Org (optional)</label>
                <input
                  id="board-gh-org"
                  className="input"
                  placeholder="penguintechinc"
                  value={ghOrg}
                  onChange={(e) => setGhOrg(e.target.value)}
                />
              </div>

              <div className="field">
                <label htmlFor="board-gh-project">GH Project # (optional)</label>
                <input
                  id="board-gh-project"
                  className="input"
                  type="number"
                  min={1}
                  placeholder="7"
                  value={ghProjectNumber}
                  onChange={(e) => setGhProjectNumber(e.target.value)}
                />
              </div>
            </div>
          </div>

          <div className="modal-footer">
            <button type="button" className="btn" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? 'Creating...' : 'Create Board'}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
