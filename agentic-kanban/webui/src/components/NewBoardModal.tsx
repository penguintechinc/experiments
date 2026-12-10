import { useState } from 'react';
import { X } from 'lucide-react';
import type { CreateBoardInput } from '../types';

interface NewBoardModalProps {
  onClose: () => void;
  onCreate: (input: CreateBoardInput) => Promise<void>;
}

export function NewBoardModal({ onClose, onCreate }: NewBoardModalProps) {
  const [name, setName] = useState('');
  const [repo, setRepo] = useState('');
  const [ghOrg, setGhOrg] = useState('');
  const [ghProjectNumber, setGhProjectNumber] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim()) {
      setError('Board name is required.');
      return;
    }

    setSubmitting(true);
    setError(null);
    try {
      const payload: CreateBoardInput = {
        name: name.trim(),
      };
      if (repo.trim()) payload.repo = repo.trim();
      if (ghOrg.trim()) payload.gh_org = ghOrg.trim();
      if (ghProjectNumber.trim()) {
        const parsed = Number.parseInt(ghProjectNumber.trim(), 10);
        if (Number.isNaN(parsed) || parsed <= 0) {
          setError('GitHub Project number must be a positive integer.');
          setSubmitting(false);
          return;
        }
        payload.gh_project_number = parsed;
      }

      await onCreate(payload);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to create board.');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="overlay-backdrop" role="dialog" aria-modal="true" aria-label="New Board">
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
                placeholder="e.g. Core Platform"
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
                placeholder="e.g. penguintechinc/agentic-kanban"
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
                  placeholder="e.g. penguintechinc"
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
                  placeholder="e.g. 12"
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
