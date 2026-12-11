import { Globe, Layers, Shield, User, Users } from 'lucide-react';
import { resolveScopeLabel } from '../types';

interface ScopeBadgeProps {
  scope?: string | null;
  scopeCode?: number;
}

/**
 * Renders a capitalized visibility scope badge (`User`, `Team`, `Tenant`, `Workspace`, `Global`).
 */
export function ScopeBadge({ scope, scopeCode }: ScopeBadgeProps) {
  const resolved = resolveScopeLabel(scope, scopeCode);
  const label = resolved.charAt(0).toUpperCase() + resolved.slice(1);

  const Icon =
    resolved === 'user'
      ? User
      : resolved === 'team'
        ? Users
        : resolved === 'tenant'
          ? Shield
          : resolved === 'global'
            ? Globe
            : Layers;

  return (
    <span className={`scope-badge scope-${resolved}`} data-scope={resolved}>
      <Icon size={11} aria-hidden="true" />
      <span>{label}</span>
    </span>
  );
}
