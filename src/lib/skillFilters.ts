import type { SkillInfo } from "./skillTypes";

export type StatusFilter = "all" | "symlinked" | "local";

export interface StatusCounts {
  all: number;
  symlinked: number;
  local: number;
}

export function toggleStatusFilter(
  current: StatusFilter,
  next: StatusFilter,
): StatusFilter {
  return current === next ? "all" : next;
}

export function applyStatusFilter(
  skills: SkillInfo[],
  filter: StatusFilter,
): SkillInfo[] {
  switch (filter) {
    case "symlinked":
      return skills.filter((skill) => skill.is_symlink);
    case "local":
      return skills.filter((skill) => !skill.is_symlink);
    default:
      return skills;
  }
}

export function getStatusCounts(skills: SkillInfo[]): StatusCounts {
  let linked = 0;
  for (const skill of skills) if (skill.is_symlink) linked++;
  return { all: skills.length, symlinked: linked, local: skills.length - linked };
}
