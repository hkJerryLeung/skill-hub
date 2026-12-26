import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { confirm as confirmDialog, open } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { relaunch } from "@tauri-apps/plugin-process";
import { check, type DownloadEvent, type Update } from "@tauri-apps/plugin-updater";
import "./styles/global.css";
import {
  FolderOpenIcon,
  GlobeIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
  TrashIcon,
} from "./components/Icons/Icons";

import {
  Sidebar,
  type AgentFilter,
  type DiscoverView,
  type SidebarItem,
} from "./components/Sidebar/Sidebar";
import { ContextMenu, type ContextMenuSection } from "./components/ContextMenu/ContextMenu";
import { Topbar } from "./components/Topbar/Topbar";
import { SkillGrid, type SelectionBox } from "./components/SkillGrid/SkillGrid";
import { SkillFlowView } from "./components/SkillFlow/SkillFlowView";
import { MarketView } from "./components/MarketView/MarketView";
import { SettingsView } from "./components/SettingsView/SettingsView";
import {
  type DragSidebarTarget,
  resolveDropTargetKey,
  resolveDragEndFallbackTarget,
  resolveDragLeaveSnapshot,
  resolveMigrationBatch,
  shouldStartPointerDrag,
} from "./lib/dragDropState";
import {
  toggleStatusFilter,
  type StatusFilter,
} from "./lib/skillFilters";
import { buildSidebarCounts } from "./lib/skillListPresentation";
import { buildBrowserSkillPresentation } from "./lib/skillBrowserPresentation";
import { getSkillId } from "./lib/skillIdentity";
import { type SkillInfo } from "./lib/skillTypes";
import { getTopbarRefreshState } from "./lib/topbarRefreshState";
import { type AppUpdateState } from "./lib/appUpdatePresentation";
import {
  buildDiscoverMenuItems,
  buildSettingsMenuItems,
  buildSidebarAgentMenuItems,
  buildSkillMenuItems,
} from "./lib/contextMenuModel";
import {
  applyDocumentSettings,
  areSettingsEqual,
  isInstallableTarget,
  resolveDefaultInstallTarget,
  resolveInitialBrowserState,
  type AgentTarget,
  type AppInfo,
  type AppSettings,
} from "./lib/appSettings";
import type {
  LocalSkillModel,
  SkillScoutRecommendation,
  SkillScoutResponse,
} from "./lib/localScoutTypes";
import { getSharedLibraryCategoryLabel } from "./lib/sharedLibraryCategories";

interface Toast {
  message: string;
  type: "success" | "error";
}

interface MigrationReport {
  succeeded: string[];
  failures: { path: string; name: string; error: string }[];
}

// Filesystem changes must stay sequential. Keep going after an individual
// conflict so a bad registration cannot suppress later independent moves.
const moveEach = async (
  batch: SkillInfo[],
  move: (skill: SkillInfo) => Promise<string>,
): Promise<MigrationReport> => {
  const report: MigrationReport = { succeeded: [], failures: [] };
  for (const skill of batch) {
    try {
      await move(skill);
      report.succeeded.push(skill.path);
    } catch (error) {
      report.failures.push({ path: skill.path, name: skill.name, error: String(error) });
    }
  }
  return report;
};

interface PointerDragState {
  skill: SkillInfo;
  startX: number;
  startY: number;
  currentX: number;
  currentY: number;
  started: boolean;
}

interface SessionStatePayload {
  filter: AgentFilter;
  search: string;
  status_filter: StatusFilter;
}

interface ContextMenuState {
  x: number;
  y: number;
  sections: ContextMenuSection[];
}

const DEFAULT_APP_UPDATE_STATE: AppUpdateState = {
  status: "idle",
  progress: 0,
  version: null,
  error: null,
};

const getBoxStyle = (box: SelectionBox | null) => {
  if (!box) return { display: "none" };
  const left = Math.min(box.startX, box.currentX);
  const top = Math.min(box.startY, box.currentY);
  const width = Math.abs(box.startX - box.currentX);
  const height = Math.abs(box.startY - box.currentY);
  return {
    left,
    top,
    width,
    height,
    position: "fixed",
    pointerEvents: "none",
    zIndex: 1000,
    border: "1px solid var(--accent-primary)",
    background: "rgba(153, 0, 17, 0.2)",
  } as React.CSSProperties;
};

const DEFAULT_SHARED_CATEGORY = "uncategorized";

const isSharedCategoryTarget = (
  value: string,
): value is `shared-category:${string}` => value.startsWith("shared-category:");

const getSharedCategoryFromTarget = (value: string | null): string | null => {
  if (!value || !isSharedCategoryTarget(value)) return null;
  return value.slice("shared-category:".length);
};

const getLocalScoutRecommendationKey = (recommendation: SkillScoutRecommendation) =>
  `${recommendation.github_url}:${recommendation.skill_name ?? ""}`;

function App() {
  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [startupError, setStartupError] = useState<string | null>(null);
  const [startupAttempt, setStartupAttempt] = useState(0);
  const [filter, setFilter] = useState<AgentFilter>("all");
  const [selectedSharedCategories, setSelectedSharedCategories] = useState<Set<string>>(new Set());
  const [collapsedSharedCategories, setCollapsedSharedCategories] = useState<Set<string>>(new Set());
  const [search, setSearch] = useState("");
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("all");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [discoverView, setDiscoverView] = useState<DiscoverView | null>(null);
  const [marketTarget, setMarketTarget] = useState("");
  const [githubInstallUrl, setGithubInstallUrl] = useState("");
  const [githubInstallSkillName, setGithubInstallSkillName] = useState("");
  const [githubInstalling, setGithubInstalling] = useState(false);
  const [localScoutModels, setLocalScoutModels] = useState<LocalSkillModel[]>([]);
  const [localScoutModelId, setLocalScoutModelId] = useState("");
  const [localScoutDetecting, setLocalScoutDetecting] = useState(false);
  const scoutDetectionStarted = useRef(false);
  const scoutConfigurationRevision = useRef(0);
  const [scoutDetectionError, setScoutDetectionError] = useState<string | null>(null);
  const [localScoutProvider, setLocalScoutProvider] = useState<LocalSkillModel["provider"]>("openai_compatible");
  const [localScoutBaseUrl, setLocalScoutBaseUrl] = useState("http://localhost:1234/v1");
  const [localScoutModel, setLocalScoutModel] = useState("");
  const [localScoutPrompt, setLocalScoutPrompt] = useState("");
  const [localScoutLastPrompt, setLocalScoutLastPrompt] = useState("");
  const [localScoutResponse, setLocalScoutResponse] = useState<SkillScoutResponse | null>(null);
  const [localScoutLoading, setLocalScoutLoading] = useState(false);
  const [localScoutError, setLocalScoutError] = useState<string | null>(null);
  const [installingLocalScoutKey, setInstallingLocalScoutKey] = useState<string | null>(null);

  const [selected, setSelected] = useState<SkillInfo | null>(null);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [selectionBox, setSelectionBox] = useState<SelectionBox | null>(null);
  const cardRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const isAddingToSelection = useRef(false);
  const initialSelection = useRef<Set<string>>(new Set());

  const draggedBatchRef = useRef<SkillInfo[]>([]);
  const [dragOverTarget, setDragOverTarget] = useState<DragSidebarTarget | null>(null);

  const [skillContent, setSkillContent] = useState("");
  const [skillFiles, setSkillFiles] = useState<string[]>([]);
  const [detailWarning, setDetailWarning] = useState("");
  const [removalError, setRemovalError] = useState("");
  const [removing, setRemoving] = useState(false);
  const removalPending = useRef(false);
  const [contentLoading, setContentLoading] = useState(false);
  const [targets, setTargets] = useState<AgentTarget[]>([]);
  const [toast, setToast] = useState<Toast | null>(null);
  const [autoCategorizing, setAutoCategorizing] = useState(false);
  const [isDragging, setIsDragging] = useState(false);
  const [dragDebug, setDragDebug] = useState("idle");
  const [dragPreview, setDragPreview] = useState<{ x: number; y: number; count: number } | null>(null);
  const detailRequestIdRef = useRef(0);
  const selectedSkillRef = useRef<SkillInfo | null>(null);
  const scanRequestIdRef = useRef(0);
  const metaRequestIdRef = useRef(0);
  const currentDropTargetRef = useRef<DragSidebarTarget | null>(null);
  const dropHandledRef = useRef(false);
  const migrationInFlightRef = useRef(false);
  const pointerDragRef = useRef<PointerDragState | null>(null);
  const suppressClickRef = useRef(false);
  const dragActiveRef = useRef(false);

  const [appSettings, setAppSettings] = useState<AppSettings | null>(null);
  const [settingsDraft, setSettingsDraft] = useState<AppSettings | null>(null);
  const [defaultSettings, setDefaultSettings] = useState<AppSettings | null>(null);
  const [appInfo, setAppInfo] = useState<AppInfo | null>(null);
  const [settingsSaving, setSettingsSaving] = useState(false);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [appUpdateState, setAppUpdateState] = useState<AppUpdateState>(
    DEFAULT_APP_UPDATE_STATE,
  );
  const pendingAppUpdateRef = useRef<Update | null>(null);

  const bootstrapCompleteRef = useRef(false);

  const activeSidebarItem: SidebarItem = settingsOpen ? "settings" : discoverView ?? filter;
  const settingsDirty =
    appSettings && settingsDraft ? !areSettingsEqual(appSettings, settingsDraft) : false;
  const localBrowserOpen = !settingsOpen && discoverView === null;
  const installTargets = targets.filter(isInstallableTarget);

  const showToast = (message: string, type: "success" | "error") => {
    setToast({ message, type });
  };

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), 3000);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const closeContextMenu = () => {
    setContextMenu(null);
  };

  const resolveCurrentDropTargetAtPoint = (
    clientX: number,
    clientY: number,
  ): DragSidebarTarget | null => {
    const target = document.elementFromPoint(clientX, clientY)
      ?.closest<HTMLElement>("[data-agent-key], [data-drop-target]");
    return resolveDropTargetKey(target?.dataset.dropTarget ?? target?.dataset.agentKey);
  };

  const openContextMenu = (
    event: React.MouseEvent,
    sections: ContextMenuSection[],
  ) => {
    event.preventDefault();
    setContextMenu({
      x: event.clientX,
      y: event.clientY,
      sections,
    });
  };

  const refreshSkills = async (options?: { reloadSelected?: boolean }) => {
    const requestId = ++scanRequestIdRef.current;
    const detailId = detailRequestIdRef.current;
    const current = selectedSkillRef.current;
    setLoading(true);
    try {
      const nextSkills = await invoke<SkillInfo[]>("scan_skills");
      if (requestId !== scanRequestIdRef.current) return false;
      setSkills(nextSkills);
      if (options?.reloadSelected && current && detailId === detailRequestIdRef.current) {
        const nextSelected =
          nextSkills.find((skill) => skill.path === current.path) ??
          nextSkills.find((skill) => skill.agent === current.agent &&
            current.canonical_path && skill.canonical_path === current.canonical_path);

        if (nextSelected) {
          await openDetail(nextSelected);
        } else {
          closeDetail();
        }
      }
      return requestId === scanRequestIdRef.current;
    } catch (error) {
      if (requestId === scanRequestIdRef.current) {
        showToast(`Could not refresh skills. ${String(error)}`, "error");
      }
      return false;
    } finally {
      if (requestId === scanRequestIdRef.current) setLoading(false);
    }
  };

  const refreshMeta = async () => {
    const requestId = ++metaRequestIdRef.current;
    try {
      const [nextTargets, nextInfo] = await Promise.all([
        invoke<AgentTarget[]>("get_agent_targets"),
        invoke<AppInfo>("get_app_info"),
      ]);
      if (requestId !== metaRequestIdRef.current) return false;
      setTargets(nextTargets);
      setAppInfo(nextInfo);
      return true;
    } catch (error) {
      if (requestId === metaRequestIdRef.current) {
        showToast(`Could not refresh agent details. ${String(error)}`, "error");
      }
      return false;
    }
  };

  const closeDetail = () => {
    detailRequestIdRef.current += 1;
    selectedSkillRef.current = null;
    setSelected(null);
    setSkillContent("");
    setSkillFiles([]);
    setContentLoading(false);
  };

  const openDetail = async (skill: SkillInfo) => {
    const requestId = ++detailRequestIdRef.current;
    cardRefs.current.get(getSkillId(skill))?.focus({ preventScroll: true });
    selectedSkillRef.current = skill;
    setSelected(skill);
    setDetailWarning("");
    setRemovalError("");
    setSkillContent("");
    setSkillFiles([]);
    setContentLoading(true);
    const [content, files] = await Promise.allSettled([
      invoke<string>("read_skill_content", { skillPath: skill.path }),
      invoke<string[]>("list_skill_files", { skillPath: skill.path }),
    ]);
    if (detailRequestIdRef.current !== requestId) return;
    const warnings: string[] = [];
    if (content.status === "fulfilled") setSkillContent(content.value);
    else warnings.push(`Could not load SKILL.md. ${String(content.reason)}`);
    if (files.status === "fulfilled") setSkillFiles(files.value);
    else warnings.push(`Could not list files. ${String(files.reason)}`);
    setDetailWarning(warnings.join(" "));
    setContentLoading(false);
  };

  const openSettings = () => {
    closeContextMenu();
    closeDetail();
    setDiscoverView(null);
    setSettingsOpen(true);
  };

  const openFilter = (nextFilter: AgentFilter) => {
    closeContextMenu();
    setSettingsOpen(false);
    setDiscoverView(null);
    if (filter !== nextFilter) setSelectedIds(new Set());
    setFilter(nextFilter);
    setStatusFilter((current) => {
      if (
        nextFilter === "Shared Library" &&
        (current === "symlinked" || current === "local")
      ) {
        return "all";
      }

      return current;
    });
  };

  const openDiscover = (view: DiscoverView) => {
    closeContextMenu();
    closeDetail();
    setSelectedIds(new Set());
    setSettingsOpen(false);
    setDiscoverView(view);
  };

  const confirmIfNeeded = async (
    message: string,
    enabled: boolean,
  ) => {
    if (!enabled) return true;
    return confirmDialog(message, { title: "Skill Gate", kind: "warning" });
  };

  useEffect(() => {
    let isActive = true;

    const loadInitialData = async () => {
      setLoading(true);
      // Skip a cancelled Strict Mode mount before invoking the native scan.
      await Promise.resolve();
      if (!isActive) return;
      const [scan, agents, settings, defaults, session, info] = await Promise.allSettled([
        invoke<SkillInfo[]>("scan_skills"),
        invoke<AgentTarget[]>("get_agent_targets"),
        invoke<AppSettings>("get_app_settings"),
        invoke<AppSettings>("get_default_app_settings"),
        invoke<SessionStatePayload>("get_browser_session_state"),
        invoke<AppInfo>("get_app_info"),
      ]);

      if (!isActive) return;
      setLoading(false);
      if (settings.status === "rejected") {
        // Never make placeholder settings editable over an unreadable file.
        setStartupError(String(settings.reason));
        return;
      }
      setStartupError(null);
      const browser = resolveInitialBrowserState(
        settings.value,
        session.status === "fulfilled"
          ? {
              filter: session.value.filter,
              search: session.value.search,
              statusFilter: session.value.status_filter,
            }
          : null,
      );
      const unavailable: string[] = [];
      if (settings.value.folder_warning) {
        openSettings();
      } else if (scan.status === "fulfilled") setSkills(scan.value);
      else unavailable.push("skills");
      if (agents.status === "fulfilled") setTargets(agents.value);
      else unavailable.push("agents");
      if (defaults.status === "fulfilled") setDefaultSettings(defaults.value);
      else unavailable.push("default settings");
      if (info.status === "fulfilled") setAppInfo(info.value);
      else unavailable.push("app information");
      if (session.status === "rejected") unavailable.push("the last session");
      if (unavailable.length) {
        showToast("Could not load " + unavailable.join(", ") + ".", "error");
      }

      setAppSettings(settings.value);
      setSettingsDraft(settings.value);
      setFilter(browser.filter);
      setSearch(browser.search);
      setStatusFilter(browser.statusFilter);
      applyDocumentSettings(settings.value);
      // Leave a damaged session intact so the owner can recover it.
      bootstrapCompleteRef.current = session.status === "fulfilled";
    };

    void loadInitialData();

    return () => {
      isActive = false;
    };
  }, [startupAttempt]);

  useEffect(() => {
    if (!appSettings) return;

    applyDocumentSettings(appSettings);

    if (appSettings.theme_mode !== "system") return;

    const mediaQuery = window.matchMedia("(prefers-color-scheme: light)");
    const listener = () => applyDocumentSettings(appSettings);
    mediaQuery.addEventListener("change", listener);

    return () => {
      mediaQuery.removeEventListener("change", listener);
    };
  }, [appSettings]);

  useEffect(() => {
    const nextInstallTargets = targets.filter(isInstallableTarget);
    const defaultTarget = resolveDefaultInstallTarget(targets);
    if (defaultTarget === "") return;
    if (
      marketTarget !== "" &&
      nextInstallTargets.some((target) => target.name === marketTarget)
    ) {
      return;
    }

    setMarketTarget(defaultTarget);
  }, [targets, marketTarget]);

  useEffect(() => {
    if (!bootstrapCompleteRef.current || !appSettings?.restore_last_session) {
      return;
    }

    const timeout = window.setTimeout(() => {
      const session: SessionStatePayload = {
        filter,
        search,
        status_filter: statusFilter,
      };

      void invoke("save_browser_session_state", { session }).catch((error) => {
        console.error("Failed to save session state:", error);
      });
    }, 250);

    return () => window.clearTimeout(timeout);
  }, [appSettings?.restore_last_session, filter, search, statusFilter]);

  const applyLocalScoutModel = (model: LocalSkillModel) => {
    setLocalScoutModelId(model.id);
    setLocalScoutProvider(model.provider);
    setLocalScoutBaseUrl(model.base_url);
    setLocalScoutModel(model.model);
    setLocalScoutError(null);
  };

  const loadLocalScoutModels = async () => {
    if (localScoutDetecting) return;
    scoutDetectionStarted.current = true;
    const revision = scoutConfigurationRevision.current;
    setLocalScoutDetecting(true);
    setScoutDetectionError(null);
    try {
      const detected = await invoke<LocalSkillModel[]>("detect_local_skill_models");
      setLocalScoutModels(detected);
      // Discovery may finish after the user has edited even just the endpoint.
      if (scoutConfigurationRevision.current !== revision) return;
      if (revision === 0 && detected.length > 0 && localScoutModel.trim() === "") {
        applyLocalScoutModel(detected[0]);
      }
      if (detected.length === 0) {
        setScoutDetectionError(
          "No local models were detected. Start Ollama, LM Studio, or enter an OpenAI-compatible endpoint manually.",
        );
      }
    } catch (error) {
      if (scoutConfigurationRevision.current === revision) setScoutDetectionError(String(error));
    } finally {
      setLocalScoutDetecting(false);
    }
  };

  const markScoutConfigurationEdited = () => {
    scoutConfigurationRevision.current += 1;
    setLocalScoutResponse(null);
    setLocalScoutLastPrompt("");
    setLocalScoutLoading(false);
    setLocalScoutError(null);
    setScoutDetectionError(null);
    setLocalScoutModelId("");
  };

  const handleSelectLocalScoutModel = (id: string) => {
    markScoutConfigurationEdited();
    const selectedModel = localScoutModels.find((model) => model.id === id);
    if (selectedModel) {
      applyLocalScoutModel(selectedModel);
    }
  };

  const handleLocalScoutProviderChange = (value: LocalSkillModel["provider"]) => {
    markScoutConfigurationEdited();
    setLocalScoutProvider(value);
  };

  const handleLocalScoutBaseUrlChange = (value: string) => {
    markScoutConfigurationEdited();
    setLocalScoutBaseUrl(value);
  };

  const handleLocalScoutModelChange = (value: string) => {
    markScoutConfigurationEdited();
    setLocalScoutModel(value);
  };

  useEffect(() => {
    if (discoverView !== "AI Install" || scoutDetectionStarted.current) return;
    void loadLocalScoutModels();
  }, [discoverView]);

  useEffect(() => {
    if (!isDragging) {
      return;
    }

    const handleWindowDragOver = (event: DragEvent) => {
      const nextTarget = resolveCurrentDropTargetAtPoint(
        event.clientX,
        event.clientY,
      );

      if (nextTarget) {
        event.preventDefault();
        if (event.dataTransfer) {
          event.dataTransfer.dropEffect = "move";
        }
      }

      currentDropTargetRef.current = nextTarget;
      setDragDebug(`window:${nextTarget ?? "none"} @ ${event.clientX},${event.clientY}`);
      setDragOverTarget((prev) => (prev === nextTarget ? prev : nextTarget));
    };

    window.addEventListener("dragover", handleWindowDragOver, true);

    return () => {
      window.removeEventListener("dragover", handleWindowDragOver, true);
    };
  }, [isDragging]);

  const handleGridMouseDown = (e: React.MouseEvent) => {
    closeContextMenu();
    if ((e.target as HTMLElement).closest(".skill-card, .shared-category-header")) {
      return;
    }

    setSelectionBox({
      startX: e.pageX,
      startY: e.pageY,
      currentX: e.pageX,
      currentY: e.pageY,
    });

    isAddingToSelection.current = e.metaKey || e.ctrlKey || e.shiftKey;
    if (isAddingToSelection.current) {
      initialSelection.current = new Set(selectedIds);
    } else {
      initialSelection.current = new Set();
      setSelectedIds(new Set());
    }

    e.preventDefault();
  };

  useEffect(() => {
    const handleMouseMove = (e: MouseEvent) => {
      if (!selectionBox) return;

      setSelectionBox((prev) => {
        if (!prev) return null;
        return { ...prev, currentX: e.pageX, currentY: e.pageY };
      });

      const minX = Math.min(selectionBox.startX, e.pageX);
      const maxX = Math.max(selectionBox.startX, e.pageX);
      const minY = Math.min(selectionBox.startY, e.pageY);
      const maxY = Math.max(selectionBox.startY, e.pageY);

      const nextSelection = new Set(initialSelection.current);

      cardRefs.current.forEach((el, id) => {
        if (!el) return;
        const rect = el.getBoundingClientRect();
        const cardMinX = rect.left + window.scrollX;
        const cardMaxX = rect.right + window.scrollX;
        const cardMinY = rect.top + window.scrollY;
        const cardMaxY = rect.bottom + window.scrollY;

        const overlap = !(
          cardMaxX < minX ||
          cardMinX > maxX ||
          cardMaxY < minY ||
          cardMinY > maxY
        );

        if (overlap) {
          nextSelection.add(id);
        }
      });

      setSelectedIds(nextSelection);
    };

    const handleMouseUp = () => {
      setSelectionBox(null);
    };

    if (selectionBox) {
      window.addEventListener("mousemove", handleMouseMove);
      window.addEventListener("mouseup", handleMouseUp);
    }

    return () => {
      window.removeEventListener("mousemove", handleMouseMove);
      window.removeEventListener("mouseup", handleMouseUp);
    };
  }, [selectionBox, selectedIds]);

  const handleCardClick = (e: React.MouseEvent, skill: SkillInfo) => {
    closeContextMenu();
    if (suppressClickRef.current) {
      suppressClickRef.current = false;
      return;
    }

    const id = getSkillId(skill);

    if (e.metaKey || e.ctrlKey || e.shiftKey) {
      const next = new Set(selectedIds);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      setSelectedIds(next);
      return;
    }

    setSelectedIds(new Set([id]));
    openDetail(skill);
  };

  const handleDragStart = (e: React.MouseEvent, skill: SkillInfo) => {
    if (e.button !== 0 || migrationInFlightRef.current) return;

    suppressClickRef.current = false;
    e.preventDefault();
    dropHandledRef.current = false;
    currentDropTargetRef.current = null;
    draggedBatchRef.current = [];
    pointerDragRef.current = {
      skill,
      startX: e.clientX,
      startY: e.clientY,
      currentX: e.clientX,
      currentY: e.clientY,
      started: false,
    };
    setDragDebug("pending");
    setDragPreview(null);
    setDragOverTarget(null);
  };

  const handleDragOver = (e: React.DragEvent, targetKey: string) => {
    if (!dragActiveRef.current || targetKey === "all") return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    currentDropTargetRef.current = targetKey as DragSidebarTarget;
    setDragDebug(`sidebar:${targetKey}`);
    if (dragOverTarget !== targetKey) {
      setDragOverTarget(targetKey as DragSidebarTarget);
    }
  };

  const handleDragLeave = (e: React.DragEvent, _targetKey: string) => {
    const nextTarget = e.relatedTarget;
    const nextSnapshot = resolveDragLeaveSnapshot(
      {
        currentDropTarget: currentDropTargetRef.current,
        dragOverTarget,
      },
      nextTarget instanceof Node && e.currentTarget.contains(nextTarget),
    );

    currentDropTargetRef.current = nextSnapshot.currentDropTarget;
    setDragDebug(`leave:${nextSnapshot.dragOverTarget ?? "none"}`);

    if (dragOverTarget !== nextSnapshot.dragOverTarget) {
      setDragOverTarget(nextSnapshot.dragOverTarget);
    }
  };

  const getDraggedSkillBatch = (allowSelectedFallback: boolean) =>
    draggedBatchRef.current.length > 0
      ? draggedBatchRef.current
      : allowSelectedFallback
        ? skills.filter((skill) => selectedIds.has(getSkillId(skill)))
        : [];

  const migrateDraggedSkills = async (
    targetKey: DragSidebarTarget,
    options?: { allowSelectedFallback?: boolean },
  ) => {
    if (targetKey === "all" || migrationInFlightRef.current) return;
    if (draggedBatchRef.current.some((skill) => !cardRefs.current.has(getSkillId(skill)))) {
      draggedBatchRef.current = [];
      return;
    }

    if (targetKey === "Bin") {
      const batch = getDraggedSkillBatch(!!options?.allowSelectedFallback);
      const movableBatch = batch.filter((skill) => skill.agent !== "Bin");

      if (batch.length === 0) return;
      if (movableBatch.length === 0) {
        draggedBatchRef.current = [];
        showToast("Selected skills are already in Bin", "error");
        return;
      }

      await executeMoveToBinBatch(movableBatch);
      draggedBatchRef.current = [];
      currentDropTargetRef.current = null;
      return;
    }

    const sharedCategory = getSharedCategoryFromTarget(targetKey);
    if (sharedCategory) {
      const batch = getDraggedSkillBatch(!!options?.allowSelectedFallback);
      const movableBatch = batch.filter(
        (skill) =>
          skill.agent !== "Shared Library" ||
          (skill.category ?? DEFAULT_SHARED_CATEGORY) !== sharedCategory,
      );

      if (batch.length === 0) return;
      if (movableBatch.length === 0) {
        draggedBatchRef.current = [];
        showToast("Selected skills are already in this category", "error");
        return;
      }

      await executeSharedCategoryBatch(movableBatch, sharedCategory);
      draggedBatchRef.current = [];
      currentDropTargetRef.current = null;
      return;
    }

    const { batch, movableBatch } = resolveMigrationBatch({
      draggedBatch: draggedBatchRef.current,
      selectedIds,
      skills,
      getSkillId,
      targetKey,
      allowSelectedFallback: !!options?.allowSelectedFallback,
    });

    if (batch.length === 0) return;

    if (movableBatch.length === 0) {
      draggedBatchRef.current = [];
      showToast(`Selected skills are already in ${targetKey}`, "error");
      return;
    }

    await executeMigrationBatch(movableBatch, targetKey as AgentFilter);
    draggedBatchRef.current = [];
    currentDropTargetRef.current = null;
  };

  const runMigration = async (
    batch: SkillInfo[],
    target: string,
    ask: boolean,
    move: () => Promise<MigrationReport>,
  ) => {
    if (batch.length === 0 || migrationInFlightRef.current) return;
    if (batch.every((skill) => skill.managed_by_magpie)) {
      showToast("Change these registrations in Magpie.", "error");
      return;
    }
    migrationInFlightRef.current = true;
    const label = batch.length === 1 ? "skill" : "skills";
    try {
      const confirmed = await confirmIfNeeded(
        `Move ${batch.length} ${label} to ${target}?`,
        ask,
      );
      if (!confirmed) return;

      const report = await move();
      const moved = new Set(report.succeeded);
      setSelectedIds((current) => new Set([...current].filter((id) => !moved.has(id))));
      // A command can fail after doing part of the work. Reload once, even
      // when the entire batch failed. Keep unrelated active details intact.
      const current = selectedSkillRef.current;
      if (target === "Bin" && current && moved.has(current.path)) closeDetail();
      const [scanned, meta] = await Promise.all([
        refreshSkills({ reloadSelected: true }),
        refreshMeta(),
      ]);
      const first = report.failures[0];
      if (first) {
        const summary = `Moved ${moved.size} of ${batch.length} ${label} to ${target}.`;
        const reason = `${first.name} failed. ${first.error}`;
        const remaining = report.failures.length - 1;
        const extra = remaining > 0 ? ` ${remaining} more failed.` : "";
        const stale = scanned && meta ? "" : " Refresh to check the library.";
        showToast(summary + " " + reason + extra + stale, "error");
      } else if (scanned && meta) {
        showToast(`Moved ${moved.size} ${label} to ${target}`, "success");
      }
    } catch (error) {
      showToast(String(error), "error");
    } finally {
      migrationInFlightRef.current = false;
      setDragOverTarget(null);
    }
  };

  const executeMoveToBinBatch = (batch: SkillInfo[]) =>
    runMigration(batch, "Bin", appSettings?.confirm_before_uninstall ?? true, () =>
      moveEach(batch, (skill) =>
        invoke<string>("move_skill_to_bin", { skillPath: skill.path }),
      ),
    );

  const executeMigrationBatch = (batch: SkillInfo[], target: AgentFilter) =>
    runMigration(batch, target, appSettings?.confirm_before_batch_migrate ?? true, () =>
      invoke<MigrationReport>("batch_migrate_skills", { skills: batch, targetAgent: target }),
    );

  const executeSharedCategoryBatch = (batch: SkillInfo[], categorySlug: string) =>
    runMigration(
      batch,
      getSharedLibraryCategoryLabel(categorySlug) ?? categorySlug,
      appSettings?.confirm_before_batch_migrate ?? true,
      () =>
        moveEach(batch, (skill) =>
          skill.agent === "Shared Library"
            ? invoke<string>("move_shared_skill_to_category", { skillPath: skill.path, categorySlug })
            : invoke<string>("install_skill_to_shared_category", { sourcePath: skill.path, categorySlug }),
        ),
    );

  const handleDragEnd = () => {
    const fallbackTarget = resolveDragEndFallbackTarget({
      currentDropTarget: currentDropTargetRef.current,
      dropHandled: dropHandledRef.current,
      migrationInFlight: migrationInFlightRef.current,
    });
    setDragDebug(`end:${fallbackTarget ?? "none"}`);
    // Clear dragActiveRef after a timeout so the sidebar click event
    // (which fires right after mouseup) still sees it as true and is suppressed.
    window.setTimeout(() => {
      dragActiveRef.current = false;
      suppressClickRef.current = false;
    }, 0);
    setIsDragging(false);
    setDragPreview(null);
    setDragOverTarget(null);

    if (fallbackTarget) {
      void migrateDraggedSkills(fallbackTarget, { allowSelectedFallback: true });
      return;
    }

    draggedBatchRef.current = [];
    currentDropTargetRef.current = null;
    dropHandledRef.current = false;
  };

  const handleDrop = async (e: React.DragEvent, targetKey: string) => {
    e.preventDefault();
    // Finder and browser drops must never act on an unrelated selection.
    if (!dragActiveRef.current || draggedBatchRef.current.length === 0) return;
    dropHandledRef.current = true;
    setDragDebug(`drop:${targetKey}`);
    setDragOverTarget(null);
    await migrateDraggedSkills(targetKey as DragSidebarTarget, { allowSelectedFallback: true });
    dropHandledRef.current = false;
  };

  useEffect(() => {
    const handlePointerMove = (event: MouseEvent) => {
      const pointerDrag = pointerDragRef.current;
      if (!pointerDrag) return;

      pointerDrag.currentX = event.clientX;
      pointerDrag.currentY = event.clientY;

      if (!pointerDrag.started) {
        const started = shouldStartPointerDrag({
          startX: pointerDrag.startX,
          startY: pointerDrag.startY,
          currentX: event.clientX,
          currentY: event.clientY,
        });

        if (!started) return;

        const id = getSkillId(pointerDrag.skill);
        let batch: SkillInfo[];
        if (selectedIds.has(id)) {
          batch = skills.filter((skill) => selectedIds.has(getSkillId(skill)));
        } else {
          setSelectedIds(new Set([id]));
          batch = [pointerDrag.skill];
        }

        draggedBatchRef.current = batch;
        pointerDrag.started = true;
        suppressClickRef.current = true;
        dragActiveRef.current = true;
        setIsDragging(true);
        setDragDebug(`pointer-start:${batch.length}`);
      }

      const nextTarget = resolveCurrentDropTargetAtPoint(
        event.clientX,
        event.clientY,
      );

      currentDropTargetRef.current = nextTarget;
      setDragPreview({
        x: event.clientX,
        y: event.clientY,
        count: draggedBatchRef.current.length,
      });
      setDragDebug(`pointer:${nextTarget ?? "none"} @ ${event.clientX},${event.clientY}`);
      if (dragOverTarget !== nextTarget) {
        setDragOverTarget(nextTarget);
      }
    };

    const handlePointerUp = (event: MouseEvent) => {
      const pointerDrag = pointerDragRef.current;
      if (!pointerDrag) return;

      pointerDragRef.current = null;

      if (pointerDrag.started) {
        currentDropTargetRef.current = resolveCurrentDropTargetAtPoint(
          event.clientX,
          event.clientY,
        );
        suppressClickRef.current = true;
        handleDragEnd();
        return;
      }

      draggedBatchRef.current = [];
      currentDropTargetRef.current = null;
      dropHandledRef.current = false;
      setDragDebug("idle");
      setDragPreview(null);
      setDragOverTarget(null);
    };

    const cancelDrag = () => {
      setSelectionBox(null);
      if (!pointerDragRef.current) return;
      pointerDragRef.current = null;
      draggedBatchRef.current = [];
      currentDropTargetRef.current = null;
      dropHandledRef.current = false;
      dragActiveRef.current = false;
      suppressClickRef.current = true;
      setDragDebug("idle");
      setIsDragging(false);
      setDragPreview(null);
      setDragOverTarget(null);
    };
    const handleEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") cancelDrag();
    };

    window.addEventListener("blur", cancelDrag);
    window.addEventListener("keydown", handleEscape);
    window.addEventListener("mousemove", handlePointerMove);
    window.addEventListener("mouseup", handlePointerUp);

    return () => {
      window.removeEventListener("blur", cancelDrag);
      window.removeEventListener("keydown", handleEscape);
      window.removeEventListener("mousemove", handlePointerMove);
      window.removeEventListener("mouseup", handlePointerUp);
    };
  }, [dragOverTarget, selectedIds, skills, appSettings]);

  const handleInstallGithub = async () => {
    const url = githubInstallUrl.trim();
    const skillName = githubInstallSkillName.trim();

    if (githubInstalling || url === "" || marketTarget === "") return;

    setGithubInstalling(true);
    try {
      const result = await invoke<string>("install_skill_from_github", {
        githubUrl: url,
        targetAgent: marketTarget,
        skillName: skillName === "" ? null : skillName,
        marketSource: null,
        marketUrl: null,
      });
      showToast(result, "success");
      setGithubInstallUrl("");
      setGithubInstallSkillName("");
      await Promise.all([
        refreshSkills({ reloadSelected: !!selected }),
        refreshMeta(),
      ]);
    } catch (error) {
      showToast(String(error), "error");
    } finally {
      setGithubInstalling(false);
    }
  };

  const handleAskLocalScout = async () => {
    const prompt = localScoutPrompt.trim();
    if (prompt === "" || localScoutLoading) return;
    const revision = scoutConfigurationRevision.current;

    setLocalScoutLastPrompt(prompt);
    setLocalScoutResponse(null);
    setScoutDetectionError(null);
    setLocalScoutLoading(true);
    setLocalScoutError(null);
    try {
      const response = await invoke<SkillScoutResponse>("chat_with_local_skill_scout", {
        request: {
          provider: localScoutProvider,
          base_url: localScoutBaseUrl,
          model: localScoutModel,
          prompt,
        },
      });
      if (revision === scoutConfigurationRevision.current) setLocalScoutResponse(response);
    } catch (error) {
      if (revision === scoutConfigurationRevision.current) setLocalScoutError(String(error));
    } finally {
      if (revision === scoutConfigurationRevision.current) setLocalScoutLoading(false);
    }
  };

  const handleInstallLocalScoutRecommendation = async (
    recommendation: SkillScoutRecommendation,
  ) => {
    const confirmed = await confirmDialog(
      `Install "${recommendation.title}" to Shared Library from ${recommendation.github_url}?`,
      { title: "Skill Gate", kind: "info" },
    );
    if (!confirmed) return;

    const recommendationKey = getLocalScoutRecommendationKey(recommendation);
    const skillName = recommendation.skill_name?.trim() ?? "";
    setInstallingLocalScoutKey(recommendationKey);
    try {
      const result = await invoke<string>("install_skill_from_github", {
        githubUrl: recommendation.github_url,
        targetAgent: "Shared Library",
        skillName: skillName === "" ? null : skillName,
        marketSource: "AI Install",
        marketUrl: null,
      });
      showToast(result, "success");
      await Promise.all([
        refreshSkills({ reloadSelected: !!selected }),
        refreshMeta(),
      ]);
    } catch (error) {
      showToast(String(error), "error");
    } finally {
      setInstallingLocalScoutKey(null);
    }
  };

  const handleRemoveSkill = async (skill: SkillInfo) => {
    if (removalPending.current || skill.managed_by_magpie) return;
    removalPending.current = true;
    setRemoving(true);
    setRemovalError("");
    const isBinSkill = skill.agent === "Bin";
    try {
      const confirmed = await confirmIfNeeded(
        isBinSkill
          ? `Delete "${skill.name}" permanently? This cannot be undone.`
          : `Move "${skill.name}" from ${skill.agent} to Bin?${
              skill.agent === "Shared Library"
                ? " Linked agent symlinks will be removed."
                : skill.is_symlink
                  ? " The source will stay where it is."
                  : ""
            }`,
        appSettings?.confirm_before_uninstall ?? true,
      );
      if (!confirmed) return;
      const command = isBinSkill ? "uninstall_skill" : "move_skill_to_bin";
      const result = await invoke<string>(command, {
        skillPath: skill.path,
      });
      showToast(result, "success");
      if (selectedSkillRef.current?.path === skill.path) {
        closeDetail();
      }
      await refreshSkills({ reloadSelected: !!selectedSkillRef.current });
      await refreshMeta();
    } catch (err) {
      if (selectedSkillRef.current?.path === skill.path) setRemovalError(String(err));
      else showToast(String(err), "error");
    } finally {
      removalPending.current = false;
      setRemoving(false);
    }
  };

  const handleStatusFilterChange = (nextFilter: StatusFilter) => {
    setStatusFilter((current) => toggleStatusFilter(current, nextFilter));
  };

  const handleSettingsChange = <K extends keyof AppSettings>(
    key: K,
    value: AppSettings[K],
  ) => {
    setSettingsDraft((current) => {
      if (!current) return current;
      const next = { ...current, [key]: value };
      if (
        key === "startup_view" &&
        value === "Shared Library" &&
        (next.startup_status_filter === "symlinked" ||
          next.startup_status_filter === "local")
      ) {
        next.startup_status_filter = "all";
      }
      setSettingsError(null);
      return next;
    });
  };

  const handleBrowseSharedLibrary = async () => {
    if (!settingsDraft) return;
    try {
      const selectedPath = await open({
        directory: true,
        multiple: false,
        defaultPath: settingsDraft.shared_library_path,
      });

      if (typeof selectedPath === "string") {
        handleSettingsChange("shared_library_path", selectedPath);
      }
    } catch (error) {
      showToast(String(error), "error");
    }
  };

  const handleBrowseBin = async () => {
    if (!settingsDraft) return;
    try {
      const selectedPath = await open({
        directory: true,
        multiple: false,
        defaultPath: settingsDraft.bin_path,
      });

      if (typeof selectedPath === "string") {
        handleSettingsChange("bin_path", selectedPath);
      }
    } catch (error) {
      showToast(String(error), "error");
    }
  };

  const handleSaveSettings = async () => {
    if (!settingsDraft) return;

    setSettingsSaving(true);
    setSettingsError(null);
    try {
      const sharedPathChanged =
        appSettings?.shared_library_path !== settingsDraft.shared_library_path;
      const saved = await invoke<AppSettings>("save_app_settings", {
        settingsPayload: settingsDraft,
      });
      setAppSettings(saved);
      setSettingsDraft(saved);
      const reconcileMessage = sharedPathChanged
        ? await invoke<string>("reconcile_shared_library_targets")
        : null;
      const [scanned, metadataLoaded] = await Promise.all([
        refreshSkills({ reloadSelected: !!selected }),
        refreshMeta(),
      ]);
      if (!scanned || !metadataLoaded) {
        setSettingsError("Settings saved. Refresh the library to see all changes.");
        return;
      }
      showToast(
        reconcileMessage ? `Settings saved. ${reconcileMessage}` : "Settings saved",
        "success",
      );
    } catch (error) {
      const message = String(error);
      setSettingsError(message);
      showToast(message, "error");
    } finally {
      setSettingsSaving(false);
    }
  };

  const handleCancelSettings = () => {
    if (!appSettings) return;
    setSettingsDraft(appSettings);
    setSettingsError(null);
  };

  const handleLoadDefaults = async () => {
    try {
      const defaults =
        defaultSettings ?? (await invoke<AppSettings>("get_default_app_settings"));
      setDefaultSettings(defaults);
      setSettingsDraft(defaults);
      setSettingsError(null);
    } catch (error) {
      showToast(String(error), "error");
    }
  };

  const handleRescan = async () => {
    const [scanned, metadataLoaded] = await Promise.all([
      refreshSkills({ reloadSelected: !!selected }),
      refreshMeta(),
    ]);
    if (scanned && metadataLoaded) showToast("Skill scan refreshed", "success");
  };

  const handleCheckForAppUpdate = async () => {
    pendingAppUpdateRef.current = null;
    setAppUpdateState({
      status: "checking",
      progress: 0,
      version: null,
      error: null,
    });

    try {
      const update = await check();

      if (!update) {
        setAppUpdateState({
          status: "up-to-date",
          progress: 0,
          version: null,
          error: null,
        });
        return;
      }

      pendingAppUpdateRef.current = update;
      setAppUpdateState({
        status: "available",
        progress: 0,
        version: update.version,
        error: null,
      });

      let downloadedBytes = 0;
      let contentLength = 0;

      await update.download((event: DownloadEvent) => {
        if (event.event === "Started") {
          downloadedBytes = 0;
          contentLength = event.data.contentLength ?? 0;
          setAppUpdateState({
            status: "downloading",
            progress: 0,
            version: update.version,
            error: null,
          });
          return;
        }

        if (event.event === "Progress") {
          downloadedBytes += event.data.chunkLength;
          const progress =
            contentLength > 0
              ? Math.min(99, Math.round((downloadedBytes / contentLength) * 100))
              : 0;
          setAppUpdateState({
            status: "downloading",
            progress,
            version: update.version,
            error: null,
          });
          return;
        }

        setAppUpdateState({
          status: "downloading",
          progress: 100,
          version: update.version,
          error: null,
        });
      });

      setAppUpdateState({
        status: "ready",
        progress: 100,
        version: update.version,
        error: null,
      });
    } catch (error) {
      const message = String(error);
      setAppUpdateState({
        status: "error",
        progress: 0,
        version: null,
        error: message,
      });
      showToast(message, "error");
    }
  };

  const handleInstallAppUpdate = async () => {
    const update = pendingAppUpdateRef.current;

    if (!update) {
      setAppUpdateState({
        status: "error",
        progress: 0,
        version: null,
        error: "No downloaded update is ready to install.",
      });
      return;
    }

    setAppUpdateState((current) => ({
      ...current,
      status: "installing",
      error: null,
    }));

    try {
      await update.install();
      await relaunch();
    } catch (error) {
      const message = String(error);
      setAppUpdateState((current) => ({
        ...current,
        status: "error",
        error: message,
      }));
      showToast(message, "error");
    }
  };

  const handleAutoCategorize = async () => {
    if (filter !== "Shared Library") return;
    if (!appSettings?.categorization_enabled) {
      showToast("Enable categorization in Settings first", "error");
      return;
    }

    const selectedSharedSkills = filtered.filter(
      (skill) => skill.agent === "Shared Library" && selectedIds.has(getSkillId(skill)),
    );
    const targetSkills =
      selectedSharedSkills.length > 0
        ? selectedSharedSkills
        : filtered.filter((skill) => skill.agent === "Shared Library");
    const skillPaths = Array.from(new Set(targetSkills.map((skill) => skill.path)));

    if (skillPaths.length === 0) {
      showToast("No shared skills available to categorize", "error");
      return;
    }

    setAutoCategorizing(true);
    try {
      const result = await invoke<{ message: string; failed: number }>(
        "auto_categorize_shared_skills",
        { skillPaths },
      );
      showToast(result.message, result.failed ? "error" : "success");
      await Promise.all([
        refreshSkills({ reloadSelected: !!selected }),
        refreshMeta(),
      ]);
    } catch (error) {
      showToast(String(error), "error");
    } finally {
      setAutoCategorizing(false);
    }
  };

  const handleRevealPath = async (path: string) => {
    try {
      await revealItemInDir(path);
    } catch (error) {
      showToast(String(error), "error");
    }
  };

  const handleOpenSettingsWithDefaults = async () => {
    openSettings();
    await handleLoadDefaults();
  };

  const handleSidebarAgentContextMenu = (
    event: React.MouseEvent,
    agent: AgentFilter,
  ) => {
    const items = buildSidebarAgentMenuItems({ agent, targets }).map((item) => ({
      ...item,
      icon:
        item.id === "reveal" ? <FolderOpenIcon size={14} /> :
        item.id === "rescan" ? <RefreshIcon size={14} /> :
        <SearchIcon size={14} />,
      onSelect: async () => {
        if (item.id === "open") {
          openFilter(agent);
          return;
        }
        if (item.id === "reveal") {
          const path = targets.find((target) => target.name === agent)?.path;
          if (path) {
            await handleRevealPath(path);
          }
          return;
        }
        if (item.id === "rescan") {
          await handleRescan();
          return;
        }
        if (item.id === "auto-categorize") {
          await handleAutoCategorize();
        }
      },
    }));

    openContextMenu(event, [{ key: "sidebar-agent", items }]);
  };

  const handleDiscoverContextMenu = (
    event: React.MouseEvent,
    view: DiscoverView,
  ) => {
    const refreshable = view === "AI Install";
    const items = buildDiscoverMenuItems({ view }).map((item) => ({
      ...item,
      disabled: item.id === "refresh-source" ? !refreshable : item.disabled,
      icon:
        item.id === "refresh-source" ? <RefreshIcon size={14} /> :
        <GlobeIcon size={14} />,
      onSelect: async () => {
        if (item.id === "open") {
          openDiscover(view);
          return;
        }
        if (item.id === "refresh-source" && refreshable) {
          if (view === "AI Install") {
            await loadLocalScoutModels();
          }
        }
      },
    }));

    openContextMenu(event, [{ key: "discover", items }]);
  };

  const handleSettingsContextMenu = (event: React.MouseEvent) => {
    const items = buildSettingsMenuItems().map((item) => ({
      ...item,
      icon: <SettingsIcon size={14} />,
      onSelect: async () => {
        if (item.id === "open-settings") {
          openSettings();
          return;
        }
        if (item.id === "load-defaults") {
          await handleOpenSettingsWithDefaults();
        }
      },
    }));

    openContextMenu(event, [{ key: "settings", items }]);
  };

  const handleSkillContextMenu = (event: React.MouseEvent, skill: SkillInfo) => {
    const id = getSkillId(skill);
    const shouldUseBatch = selectedIds.size > 1 && selectedIds.has(id);
    const menuSkills = shouldUseBatch
      ? skills.filter((candidate) => selectedIds.has(getSkillId(candidate)))
      : [skill];

    if (!shouldUseBatch) {
      setSelectedIds(new Set([id]));
    }

    const menuModel = buildSkillMenuItems({
      selectedSkills: menuSkills,
    });

    const toMenuSections = (): ContextMenuSection[] => {
      const singleSkill = menuSkills[0];
      return [
        {
          key: "primary",
          items: menuModel.primary.map((item) => ({
            ...item,
            icon:
              item.id === "reveal" ? <FolderOpenIcon size={14} /> :
              <SearchIcon size={14} />,
            onSelect: async () => {
              if (item.id === "open-details") {
                await openDetail(singleSkill);
                return;
              }
              if (item.id === "reveal") {
                await handleRevealPath(singleSkill.path);
              }
            },
          })),
        },
        {
          key: "danger",
          items: menuModel.danger.map((item) => ({
            ...item,
            icon: <TrashIcon size={14} />,
            onSelect: async () => {
              await handleRemoveSkill(singleSkill);
            },
          })),
        },
      ];
    };

    openContextMenu(event, toMenuSections());
  };

  useEffect(() => {
    if (
      filter === "Shared Library" &&
      (statusFilter === "symlinked" || statusFilter === "local")
    ) {
      setStatusFilter("all");
    }
  }, [filter, statusFilter]);

  const {
    skills: filtered,
    statusCounts,
    sharedCategoryGroups,
    sharedCategoryCounts,
  } = useMemo(
    () => buildBrowserSkillPresentation(skills, filter, search, statusFilter, selectedSharedCategories),
    [skills, filter, search, statusFilter, selectedSharedCategories],
  );

  useEffect(() => {
    setCollapsedSharedCategories((current) => {
      const activeGroups = new Set(sharedCategoryGroups.map((group) => group.slug));
      const next = new Set(
        Array.from(current).filter((slug) => activeGroups.has(slug)),
      );

      return next.size === current.size ? current : next;
    });
  }, [sharedCategoryGroups]);

  // Search, status changes and collapsed sections can hide prior selections.
  // A later drag or context menu must act only on rows still in the library view.
  useEffect(() => {
    if (loading || !localBrowserOpen) return;
    setSelectedIds((ids) => {
      if (ids.size === 0) return ids;
      const visible = new Set(Array.from(ids).filter((id) => cardRefs.current.has(id)));
      return visible.size === ids.size ? ids : visible;
    });
  }, [filtered, collapsedSharedCategories, loading, localBrowserOpen]);

  const sidebarCounts = useMemo(() => buildSidebarCounts(skills), [skills]);
  const countByAgent = (agent: string) => sidebarCounts.get(agent) ?? 0;

  const topbarRefreshState = getTopbarRefreshState({
    loading,
  });

  if (startupError !== null) {
    return (
      <main className="empty-state" role="alert">
        <h3>Could not open settings</h3>
        <p>{startupError}</p>
        <button
          className="market-btn"
          type="button"
          disabled={loading}
          onClick={() => setStartupAttempt((attempt) => attempt + 1)}
        >
          Retry
        </button>
      </main>
    );
  }

  if (!appSettings) {
    return <main className="loading-container" role="status">Opening library...</main>;
  }

  return (
    <div style={{ display: "flex", height: "100vh", width: "100vw" }}>
      {selectionBox && localBrowserOpen && <div style={getBoxStyle(selectionBox)} />}

      <div
        id="drag-ghost"
        style={{
          position: "fixed",
          top: "-1000px",
          background: "var(--bg-panel)",
          border: "1px solid var(--accent-primary)",
          padding: "8px 12px",
          borderRadius: "8px",
          color: "var(--text-primary)",
          fontSize: "14px",
          fontWeight: 500,
          boxShadow: "var(--shadow-md)",
          zIndex: 9999,
        }}
      >
        Moving items
      </div>

      {isDragging && appSettings?.show_drag_debug_overlay && (
        <div
          style={{
            position: "fixed",
            right: 16,
            bottom: 16,
            zIndex: 10001,
            padding: "8px 10px",
            borderRadius: "8px",
            border: "1px solid var(--accent-primary)",
            background: "rgba(18, 18, 20, 0.92)",
            color: "var(--text-primary)",
            fontSize: "12px",
            lineHeight: 1.4,
            pointerEvents: "none",
            whiteSpace: "pre-line",
          }}
        >
          {`drag=${dragDebug}\ntarget=${dragOverTarget ?? "none"}`}
        </div>
      )}

      {dragPreview && localBrowserOpen && (
        <div
          style={{
            position: "fixed",
            left: dragPreview.x + 14,
            top: dragPreview.y + 14,
            zIndex: 10002,
            padding: "8px 12px",
            borderRadius: "10px",
            border: "1px solid var(--accent-primary)",
            background: "var(--bg-panel)",
            color: "var(--text-primary)",
            fontSize: "14px",
            fontWeight: 500,
            boxShadow: "var(--shadow-md)",
            pointerEvents: "none",
          }}
        >
          {`Moving ${dragPreview.count} items`}
        </div>
      )}

      <Sidebar
        activeItem={activeSidebarItem}
        setFilter={openFilter}
        onOpenDiscover={openDiscover}
        onOpenSettings={openSettings}
        onAgentContextMenu={handleSidebarAgentContextMenu}
        onDiscoverContextMenu={handleDiscoverContextMenu}
        onSettingsContextMenu={handleSettingsContextMenu}
        countByAgent={countByAgent}
        dragOverTarget={dragOverTarget}
        dragActiveRef={dragActiveRef}
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
      />

      <main style={{ flex: 1, display: "flex", flexDirection: "column", overflow: "hidden" }}>
        {settingsOpen ? (
          settingsDraft && (
            <SettingsView
              draftSettings={settingsDraft}
              targets={targets}
              appInfo={appInfo}
              saving={settingsSaving}
              dirty={settingsDirty}
              error={settingsError}
              appUpdateState={appUpdateState}
              onSettingsChange={handleSettingsChange}
              onBrowseSharedLibrary={handleBrowseSharedLibrary}
              onBrowseBin={handleBrowseBin}
              onSave={handleSaveSettings}
              onCancel={handleCancelSettings}
              onLoadDefaults={handleLoadDefaults}
              onRescan={handleRescan}
              onRevealPath={handleRevealPath}
              onCheckAppUpdate={handleCheckForAppUpdate}
              onInstallAppUpdate={handleInstallAppUpdate}
            />
          )
        ) : discoverView ? (
          <MarketView
            view={discoverView}
            installTarget={marketTarget}
            setInstallTarget={setMarketTarget}
            installTargets={installTargets}
            githubInstallUrl={githubInstallUrl}
            setGithubInstallUrl={setGithubInstallUrl}
            githubInstallSkillName={githubInstallSkillName}
            setGithubInstallSkillName={setGithubInstallSkillName}
            onInstallGithub={handleInstallGithub}
            githubInstalling={githubInstalling}
            localScoutModels={localScoutModels}
            localScoutModelId={localScoutModelId}
            onSelectLocalScoutModel={handleSelectLocalScoutModel}
            localScoutDetecting={localScoutDetecting}
            localScoutProvider={localScoutProvider}
            setLocalScoutProvider={handleLocalScoutProviderChange}
            localScoutBaseUrl={localScoutBaseUrl}
            setLocalScoutBaseUrl={handleLocalScoutBaseUrlChange}
            localScoutModel={localScoutModel}
            setLocalScoutModel={handleLocalScoutModelChange}
            localScoutPrompt={localScoutPrompt}
            setLocalScoutPrompt={setLocalScoutPrompt}
            localScoutLastPrompt={localScoutLastPrompt}
            localScoutResponse={localScoutResponse}
            localScoutLoading={localScoutLoading}
            localScoutError={localScoutError ?? scoutDetectionError}
            onRefreshLocalScoutModels={loadLocalScoutModels}
            onAskLocalScout={handleAskLocalScout}
            onInstallLocalScoutRecommendation={handleInstallLocalScoutRecommendation}
            installingLocalScoutKey={installingLocalScoutKey}
          />
        ) : (
          <>
            <Topbar
              filter={filter}
              search={search}
              setSearch={setSearch}
              statusFilter={statusFilter}
              statusCounts={statusCounts}
              sharedCategoryCounts={sharedCategoryCounts}
              selectedSharedCategories={selectedSharedCategories}
              refreshing={topbarRefreshState.spinning}
              refreshDisabled={topbarRefreshState.disabled}
              refreshLabel={topbarRefreshState.label}
              autoCategorizing={autoCategorizing}
              categorizationEnabled={appSettings?.categorization_enabled ?? false}
              onStatusFilterChange={handleStatusFilterChange}
              onToggleSharedCategory={(slug) => {
                setSelectedSharedCategories((current) => {
                  const next = new Set(current);
                  if (next.has(slug)) next.delete(slug);
                  else next.add(slug);
                  return next;
                });
              }}
              onClearSharedCategories={() => {
                setSelectedSharedCategories(new Set());
              }}
              onRefresh={handleRescan}
              onAutoCategorize={handleAutoCategorize}
            />

            <SkillGrid
              filtered={filtered}
              sharedCategoryGroups={sharedCategoryGroups}
              isSharedLibraryView={filter === "Shared Library"}
              collapsedSharedCategories={collapsedSharedCategories}
              dragOverTarget={dragOverTarget}
              loading={loading}
              search={search}
              selectedIds={selectedIds}
              activeDetailId={selected ? getSkillId(selected) : undefined}
              cardRefs={cardRefs}
              onGridMouseDown={handleGridMouseDown}
              onCardClick={handleCardClick}
              onCardMouseDown={handleDragStart}
              onCardContextMenu={handleSkillContextMenu}
              onToggleSharedCategory={(slug) => {
                setCollapsedSharedCategories((current) => {
                  const next = new Set(current);
                  if (next.has(slug)) next.delete(slug);
                  else next.add(slug);
                  return next;
                });
              }}
              onSharedCategoryDragOver={(event, slug) => {
                handleDragOver(event, `shared-category:${slug}`);
              }}
              onSharedCategoryDragLeave={(event, slug) => {
                handleDragLeave(event, `shared-category:${slug}`);
              }}
              onSharedCategoryDrop={(event, slug) => {
                void handleDrop(event, `shared-category:${slug}`);
              }}
            />
          </>
        )}
      </main>

      {localBrowserOpen && selected && (
        <SkillFlowView
          key={selected.path}
          selected={selected}
          contentLoading={contentLoading}
          warning={[detailWarning, removalError].filter(Boolean).join(" ")}
          removing={removing}
          skillContent={skillContent}
          skillFiles={skillFiles}
          onClose={closeDetail}
          onRemove={handleRemoveSkill}
        />
      )}

      {contextMenu && (
        <ContextMenu
          x={contextMenu.x}
          y={contextMenu.y}
          sections={contextMenu.sections}
          onClose={closeContextMenu}
        />
      )}

      {toast && (
        <div className={`toast ${toast.type}`} role={toast.type === "error" ? "alert" : "status"}>
          {toast.message}
        </div>
      )}
    </div>
  );
}

export default App;
