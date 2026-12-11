import {
  Bot,
  CircleDashed,
  Code2,
  Cpu,
  Sparkles,
  Terminal,
  User,
} from 'lucide-react';
import { normalizeAgentProvider } from '../types';

interface AgentBadgeProps {
  provider?: string | number | null;
  labelOverride?: string;
}

/**
 * Renders a color-coded badge with icon for claude, codex, agy, opencode,
 * orca, human, or unassigned agents.
 */
export function AgentBadge({ provider, labelOverride }: AgentBadgeProps) {
  const variant = normalizeAgentProvider(provider);
  const displayLabel =
    labelOverride ??
    (typeof provider === 'string' && provider.trim() ? provider : variant);

  const Icon =
    variant === 'claude'
      ? Sparkles
      : variant === 'codex'
        ? Terminal
        : variant === 'agy'
          ? Bot
          : variant === 'opencode'
            ? Code2
            : variant === 'orca'
              ? Cpu
              : variant === 'human'
                ? User
                : CircleDashed;

  return (
    <span className={`agent-badge agent-${variant}`} data-agent={variant}>
      <Icon size={11} aria-hidden="true" />
      <span>{displayLabel}</span>
    </span>
  );
}
