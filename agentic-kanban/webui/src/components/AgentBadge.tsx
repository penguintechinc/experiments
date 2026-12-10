import { Bot, Sparkles, Terminal, User, CircleDashed } from 'lucide-react';

interface AgentBadgeProps {
  provider?: string | null;
}

const KNOWN = new Set(['claude', 'agy', 'codex', 'human', 'unassigned']);

export function AgentBadge({ provider }: AgentBadgeProps) {
  const normalized = (provider || 'unassigned').toLowerCase();
  const variant = KNOWN.has(normalized) ? normalized : 'unassigned';

  const Icon =
    variant === 'claude'
      ? Sparkles
      : variant === 'agy'
        ? Bot
        : variant === 'codex'
          ? Terminal
          : variant === 'human'
            ? User
            : CircleDashed;

  return (
    <span className={`agent-badge agent-${variant}`} data-agent={variant}>
      <Icon size={11} aria-hidden="true" />
      <span>{provider || 'unassigned'}</span>
    </span>
  );
}
