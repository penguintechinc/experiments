import type { TaskPriority } from '../types';

interface PriorityPillProps {
  priority: TaskPriority;
}

export function PriorityPill({ priority }: PriorityPillProps) {
  return (
    <span className={`priority-pill priority-${priority}`} data-priority={priority}>
      {priority}
    </span>
  );
}
