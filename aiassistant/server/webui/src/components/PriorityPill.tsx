import type { TaskPriority } from '../types';

interface PriorityPillProps {
  priority: TaskPriority | string;
}

/**
 * Displays a compact uppercase priority pill for Kanban tasks (`low` through `critical`).
 */
export function PriorityPill({ priority }: PriorityPillProps) {
  const normalized = (priority || 'medium').toLowerCase();
  return (
    <span className={`priority-pill priority-${normalized}`} data-priority={normalized}>
      {normalized}
    </span>
  );
}
