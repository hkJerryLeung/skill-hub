import { applyStatusFilter, getStatusCounts, type StatusCounts, type StatusFilter } from "./skillFilters.ts";
import type { SkillInfo } from "./skillTypes";
import {
  DEFAULT_SHARED_CATEGORY_SLUG,
  getSharedLibraryCategoryLabel,
  SHARED_LIBRARY_CATEGORIES,
} from "./sharedLibraryCategories.ts";

export interface SharedCategoryPresentation {
  slug: string;
  label: string;
  skills: SkillInfo[];
}

export interface SharedCategoryCount {
  slug: string;
  label: string;
  count: number;
}

interface SkillPresentation {
  skills: SkillInfo[];
  statusCounts: StatusCounts;
  sharedCategoryGroups: SharedCategoryPresentation[];
  sharedCategoryCounts: SharedCategoryCount[];
}

const sourceKey = (skill: SkillInfo) => skill.canonical_path || skill.path;

export function buildSidebarCounts(skills: SkillInfo[]): ReadonlyMap<string, number> {
  const sources = new Set<string>();
  const shared = new Set<string>();
  const counts = new Map<string, number>();
  for (const skill of skills) {
    if (skill.agent !== "Bin") sources.add(sourceKey(skill));
    if (skill.agent === "Shared Library") shared.add(sourceKey(skill));
    else counts.set(skill.agent, (counts.get(skill.agent) ?? 0) + 1);
  }
  counts.set("all", sources.size);
  counts.set("Shared Library", shared.size);
  return counts;
}

function groupSources(skills: SkillInfo[], sharedOnly: boolean): SkillInfo[] {
  // Map preserves the first scan position, even if a later row is the preferred source.
  const groups = new Map<string, { source: SkillInfo; linked: boolean }>();
  for (const skill of skills) {
    if (skill.agent === "Bin") continue;
    const key = sourceKey(skill);
    const group = groups.get(key);
    if (!group) {
      groups.set(key, { source: skill, linked: skill.is_symlink });
      continue;
    }
    group.linked ||= skill.is_symlink;
    const current = group.source;
    const shared = skill.agent === "Shared Library";
    const currentShared = current.agent === "Shared Library";
    // Shared Library always shows its own first entry. All prefers a local
    // Shared entry, then another local install, then the first alias.
    const prefer = sharedOnly
      ? shared && !currentShared
      : !skill.is_symlink && (current.is_symlink || (shared && !currentShared));
    if (prefer) group.source = skill;
  }

  const rows: SkillInfo[] = [];
  for (const { source, linked } of groups.values()) {
    if (sharedOnly && source.agent !== "Shared Library") continue;
    rows.push(source.is_symlink === linked ? source : { ...source, is_symlink: linked });
  }
  return rows;
}

function getSharedCategorySlug(skill: SkillInfo): string {
  return skill.category ?? DEFAULT_SHARED_CATEGORY_SLUG;
}

function getSharedCategoryOrder(slug: string): number {
  const index = SHARED_LIBRARY_CATEGORIES.findIndex((category) => category.slug === slug);
  return index === -1 ? SHARED_LIBRARY_CATEGORIES.length : index;
}

function buildSharedCategoryGroups(skills: SkillInfo[]): SharedCategoryPresentation[] {
  const groups = new Map<string, SkillInfo[]>();

  skills.forEach((skill) => {
    const slug = getSharedCategorySlug(skill);
    const bucket = groups.get(slug);
    if (bucket) {
      bucket.push(skill);
      return;
    }

    groups.set(slug, [skill]);
  });

  return Array.from(groups.entries())
    .sort((left, right) => getSharedCategoryOrder(left[0]) - getSharedCategoryOrder(right[0]))
    .map(([slug, groupedSkills]) => ({
      slug,
      label: getSharedLibraryCategoryLabel(slug) ?? slug,
      skills: groupedSkills,
    }));
}

function buildSharedCategoryCounts(skills: SkillInfo[]): SharedCategoryCount[] {
  const counts = new Map<string, number>();

  skills.forEach((skill) => {
    const slug = getSharedCategorySlug(skill);
    counts.set(slug, (counts.get(slug) ?? 0) + 1);
  });

  return SHARED_LIBRARY_CATEGORIES.map((category) => ({
    slug: category.slug,
    label: category.label,
    count: counts.get(category.slug) ?? 0,
  }));
}

export function buildSkillPresentation(
  skills: SkillInfo[],
  agentFilter: string,
  statusFilter: StatusFilter = "all",
  selectedSharedCategories: ReadonlySet<string> = new Set<string>(),
): SkillPresentation {
  const sharedOnly = agentFilter === "Shared Library";
  const rows = sharedOnly || agentFilter === "all"
    ? groupSources(skills, sharedOnly)
    : skills.filter((skill) => skill.agent === agentFilter);
  const statusCounts = getStatusCounts(rows);
  const visible = applyStatusFilter(rows, statusFilter);

  if (!sharedOnly) {
    return { skills: visible, statusCounts, sharedCategoryGroups: [], sharedCategoryCounts: [] };
  }

  const sharedCategoryGroups = buildSharedCategoryGroups(visible).filter(
    (group) => selectedSharedCategories.size === 0 || selectedSharedCategories.has(group.slug),
  );
  return {
    skills: sharedCategoryGroups.flatMap((group) => group.skills),
    statusCounts,
    sharedCategoryGroups,
    sharedCategoryCounts: buildSharedCategoryCounts(visible),
  };
}
