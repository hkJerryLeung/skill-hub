import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import type { SkillInfo } from "../../lib/skillTypes";
import "./SkillFlowView.css";
import { getSharedLibraryCategoryLabel } from "../../lib/sharedLibraryCategories";
import {
  CloseIcon,
  FolderOpenIcon,
  TrashIcon,
} from "../Icons/Icons";

interface SkillFlowViewProps {
  selected: SkillInfo | null;
  contentLoading: boolean;
  skillContent: string;
  skillFiles: string[];
  warning: string;
  removing: boolean;
  onClose: () => void;
  onRemove: (skill: SkillInfo) => void | Promise<void>;
}


type Canvas = typeof import("./SkillFlowCanvas").SkillFlowCanvas;

export function SkillFlowView({
  selected,
  contentLoading,
  skillContent,
  skillFiles,
  warning,
  removing,
  onClose,
  onRemove,
}: SkillFlowViewProps) {
  const dialog = useRef<HTMLDialogElement>(null);

  useLayoutEffect(() => {
    const current = dialog.current;
    if (!current) return;
    current.showModal();
    current.querySelector<HTMLButtonElement>(".skill-flow-close")?.focus();
    return () => current.close();
  }, [selected?.path]);

  const [Canvas, setCanvas] = useState<Canvas | null>(null);
  const [canvasError, setCanvasError] = useState(false);
  const [revealError, setRevealError] = useState("");

  useEffect(() => {
    let active = true;
    void import("./SkillFlowCanvas").then(
      (module) => { if (active) setCanvas(() => module.SkillFlowCanvas); },
      () => { if (active) setCanvasError(true); },
    );
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (!selected) return;

    const handleEscapeKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      onClose();
    };

    document.addEventListener("keydown", handleEscapeKeyDown);
    return () => {
      document.removeEventListener("keydown", handleEscapeKeyDown);
    };
  }, [onClose, selected]);

  if (!selected) return null;

  const categoryLabel =
    getSharedLibraryCategoryLabel(
      selected.category ?? (selected.agent === "Shared Library" ? "uncategorized" : null),
    ) ?? "Not categorized";
  const removeLabel =
    selected.agent === "Bin" ? "Delete Permanently" : "Move to Bin";

  return (
    <dialog ref={dialog} className="skill-flow-workspace" aria-labelledby="flow-title">
      <header className="skill-flow-header">
        <div className="skill-flow-title-group">
          <span className="skill-flow-eyebrow">Skill Flow</span>
          <h3 id="flow-title">{selected.name}</h3>
          <div className="skill-flow-meta-row">
            <span>{selected.agent}</span>
            <span>{selected.is_symlink ? "SYMLINK" : "LOCAL"}</span>
            <span>{categoryLabel}</span>
            {selected.managed_by_magpie && <span>Managed by Magpie</span>}
          </div>
        </div>

        <div className="skill-flow-actions">
          <button
            className="skill-flow-action-button"
            type="button"
            onClick={async () => {
              setRevealError("");
              try {
                await revealItemInDir(selected.path);
              } catch {
                setRevealError("Could not reveal this skill. Refresh the library and try again.");
              }
            }}
            title="Reveal in Finder"
          >
            <FolderOpenIcon size={14} />
            Reveal
          </button>
          {!selected.managed_by_magpie && (
            <button
              className="skill-flow-action-button skill-flow-action-button-danger"
              type="button"
              disabled={removing}
              onClick={() => void onRemove(selected)}
              title={removeLabel}
            >
              <TrashIcon size={14} />
              {removeLabel}
            </button>
          )}
          <button
            className="skill-flow-close"
            type="button"
            onClick={onClose}
            aria-label="Close skill flow"
          >
            <CloseIcon size={14} />
          </button>
        </div>
      </header>

      {(warning || revealError) && (
        <div className="skill-flow-warning" role="alert">
          {[warning, revealError].filter(Boolean).join(" ")}
        </div>
      )}

      <main className="skill-flow-canvas">
        {canvasError ? (
          <div className="skill-flow-loading" role="alert">
            Could not load the graph. Close this view and try again.
          </div>
        ) : contentLoading || !Canvas ? (
          <div className="skill-flow-loading" role="status">
            <div className="skill-flow-spinner" />
            Loading skill flow...
          </div>
        ) : (
          <Canvas
            selected={selected}
            skillContent={skillContent}
            skillFiles={skillFiles}
          />
        )}
      </main>
    </dialog>
  );
}
