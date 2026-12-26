import { useEffect, useMemo, useRef, useState } from "react";
import {
  Background,
  BackgroundVariant,
  Handle,
  MarkerType,
  PanOnScrollMode,
  Position,
  ReactFlow,
  type Edge,
  type Node,
  type NodeProps,
  useNodesState,
} from "@xyflow/react";
import { invoke } from "@tauri-apps/api/core";
import "@xyflow/react/dist/style.css";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import type { SkillInfo } from "../../lib/skillTypes";
import {
  buildSkillFlowGraph,
  SKILL_FLOW_BRANCH_SOURCE_HANDLE,
  SKILL_FLOW_BRANCH_TARGET_HANDLE,
  SKILL_FLOW_MAIN_SOURCE_HANDLE,
  SKILL_FLOW_MAIN_TARGET_HANDLE,
  type SkillFlowFile,
  type SkillFlowNode,
} from "../../lib/skillFlowPresentation";
import { FolderOpenIcon } from "../Icons/Icons";

interface SkillNodeData extends Record<string, unknown> {
  node: SkillFlowNode;
  skillPath: string;
}

type SkillReactNode = Node<SkillNodeData, "skill">;
type SkillReactEdge = Edge<Record<string, never>, "smoothstep">;

const nodeTypes = {
  skill: SkillFlowNodeCard,
};

function SkillFlowNodeCard({ data }: NodeProps<SkillReactNode>) {
  const { node, skillPath } = data;
  const hasMainTargetHandle = node.kind !== "overview" && node.kind !== "file";
  const hasBranchTargetHandle = node.kind === "file";
  const hasSourceHandles = node.kind !== "file";

  return (
    <article className={`skill-flow-node skill-flow-node--${node.kind}`}>
      {hasMainTargetHandle && (
        <Handle
          id={SKILL_FLOW_MAIN_TARGET_HANDLE}
          type="target"
          position={Position.Left}
          className="skill-flow-handle skill-flow-handle--main"
          isConnectable={false}
        />
      )}
      {hasBranchTargetHandle && (
        <Handle
          id={SKILL_FLOW_BRANCH_TARGET_HANDLE}
          type="target"
          position={Position.Top}
          className="skill-flow-handle skill-flow-handle--branch"
          isConnectable={false}
        />
      )}
      <div className="skill-flow-node-header">
        <span className="skill-flow-node-kind">{node.kind}</span>
        <h4>{node.title}</h4>
        {node.subtitle && <p>{node.subtitle}</p>}
      </div>
      {node.kind === "file" ? (
        <FilePreview key={node.file?.relativePath} file={node.file} skillPath={skillPath} fallback={node.body} />
      ) : (
        <pre
          className="skill-flow-node-body nowheel nodrag nopan"
          onWheelCapture={(event) => event.stopPropagation()}
        >
          {node.body}
        </pre>
      )}
      {hasSourceHandles && (
        <>
          <Handle
            id={SKILL_FLOW_MAIN_SOURCE_HANDLE}
            type="source"
            position={Position.Right}
            className="skill-flow-handle skill-flow-handle--main"
            isConnectable={false}
          />
          <Handle
            id={SKILL_FLOW_BRANCH_SOURCE_HANDLE}
            type="source"
            position={Position.Bottom}
            className="skill-flow-handle skill-flow-handle--branch"
            isConnectable={false}
          />
        </>
      )}
    </article>
  );
}

const joinSkillFilePath = (skillPath: string, relativePath: string) => {
  const basePath = skillPath.endsWith("/") ? skillPath.slice(0, -1) : skillPath;
  const filePath = relativePath.startsWith("/") ? relativePath.slice(1) : relativePath;
  return `${basePath}/${filePath}`;
};

type Preview =
  | { type: "text"; text: string }
  | { type: "media"; url: string }
  | { type: "error"; message: string };

const mediaType = (extension: string) => {
  if (extension === "pdf") return "application/pdf";
  if (extension === "svg") return "image/svg+xml";
  if (extension === "jpg") return "image/jpeg";
  return "image/" + extension;
};

function FilePreview({
  file,
  skillPath,
  fallback,
}: {
  file?: SkillFlowFile;
  skillPath: string;
  fallback: string;
}) {
  const [preview, setPreview] = useState<Preview | null>(null);
  const container = useRef<HTMLDivElement>(null);
  const previewable = file && (file.kind === "image" || file.extension === "pdf" ||
    file.kind === "text" || file.kind === "code" || file.kind === "data");

  useEffect(() => {
    const target = container.current;
    if (!target || !file || !previewable) return;
    let active = true;
    let objectUrl: string | undefined;
    const load = async () => {
      try {
        const bytes = await invoke<ArrayBuffer>("read_skill_preview", {
          skillPath, relativePath: file.relativePath,
        });
        if (!active) return;
        if (file.kind === "image" || file.extension === "pdf") {
          objectUrl = URL.createObjectURL(new Blob([bytes], { type: mediaType(file.extension) }));
          setPreview({ type: "media", url: objectUrl });
        } else {
          // Source files (including HTML) are shown literally in the WebView.
          const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
          setPreview({ type: "text", text });
        }
      } catch (error) {
        if (active) setPreview({
          type: "error",
          message: String(error).includes("Too large") ? "Too large to preview" : "Preview unavailable",
        });
      }
    };

    // React Flow measures every node once. Measuring a file card should
    // never start a read of a distant attachment.
    const observer = new IntersectionObserver((entries) => {
      if (!active || !entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      void load();
    }, { rootMargin: "180px" });
    observer.observe(target);
    return () => {
      active = false;
      observer.disconnect();
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [file, previewable, skillPath]);

  if (!file) return <div className="skill-flow-empty">{fallback}</div>;
  const filePath = joinSkillFilePath(skillPath, file.relativePath);

  return (
    <div ref={container} className="skill-flow-attachment">
      {previewable && !preview && <div className="skill-flow-empty">Loading preview...</div>}
      {preview?.type === "text" && (
        <pre
          className="skill-flow-node-body nowheel nodrag nopan"
          onWheelCapture={(event) => event.stopPropagation()}
        >
          {preview.text}
        </pre>
      )}
      {preview?.type === "media" && file.kind === "image" && (
        <div
          className="skill-flow-file-preview nowheel nodrag nopan"
          onWheelCapture={(event) => event.stopPropagation()}
        >
          <img
            className="skill-flow-file-preview-image"
            decoding="async"
            src={preview.url}
            alt={file.label}
            onError={() => setPreview({ type: "error", message: "Image unavailable" })}
          />
        </div>
      )}
      {preview?.type === "media" && file.extension === "pdf" && (
        <iframe
          className="skill-flow-file-preview-frame nowheel nodrag nopan"
          title={file.relativePath}
          sandbox=""
          src={preview.url}
        />
      )}
      {(!previewable || preview?.type === "error" || file.extension === "pdf") && (
        <div className="skill-flow-file-card">
          {preview?.type === "error" && <span>{preview.message}</span>}
          <button
            className="skill-flow-file-card-button nodrag nopan"
            type="button"
            onClick={async () => {
              try {
                await revealItemInDir(filePath);
              } catch {
                setPreview({ type: "error", message: "Could not reveal file" });
              }
            }}
          >
            <FolderOpenIcon size={14} />
            Reveal
          </button>
        </div>
      )}
    </div>
  );
}

export function SkillFlowCanvas({
  selected,
  skillContent,
  skillFiles,
}: {
  selected: SkillInfo;
  skillContent: string;
  skillFiles: string[];
}) {
  const graph = useMemo(() => {
    return buildSkillFlowGraph({
      skill: selected,
      skillContent,
      skillFiles,
    });
  }, [selected, skillContent, skillFiles]);

  const initialNodes = useMemo<SkillReactNode[]>(
    () =>
      graph.nodes.map((node) => ({
        id: node.id,
        type: "skill",
        position: node.position,
        data: {
          node,
          skillPath: selected.path,
        },
        draggable: true,
      })),
    [graph, selected.path],
  );
  const [nodes, setNodes, onNodesChange] = useNodesState<SkillReactNode>(initialNodes);

  useEffect(() => {
    setNodes(initialNodes);
  }, [initialNodes, setNodes]);

  const edges = useMemo<SkillReactEdge[]>(
    () =>
      graph.edges.map((edge) => ({
        id: edge.id,
        source: edge.source,
        target: edge.target,
        sourceHandle: edge.sourceHandle,
        targetHandle: edge.targetHandle,
        type: "smoothstep",
        markerEnd: {
          type: MarkerType.ArrowClosed,
        },
        style: {
          stroke: "var(--border-strong)",
          strokeWidth: 1.5,
        },
      })),
    [graph],
  );

  // Fitting a long branch to minimum zoom otherwise opens halfway down the
  // attachment list, often hundreds of screens from the first instruction.
  const startAtFirstSection = initialNodes.length > 3;
  return (
    <ReactFlow
      nodes={nodes}
      edges={edges}
      nodeTypes={nodeTypes}
      onNodesChange={onNodesChange}
      nodesConnectable={false}
      panOnScroll={true}
      panOnScrollMode={PanOnScrollMode.Free}
      zoomOnScroll={false}
      zoomActivationKeyCode="Alt"
      noWheelClassName="nowheel"
      onlyRenderVisibleElements={initialNodes.length > 24}
      fitView={!startAtFirstSection}
      defaultViewport={{ x: -30, y: -52, zoom: 0.9 }}
      fitViewOptions={{ padding: 0.18 }}
      minZoom={0.35}
      maxZoom={1.6}
    >
      <Background
        color="var(--border-default)"
        gap={28}
        size={1}
        variant={BackgroundVariant.Lines}
      />
    </ReactFlow>
  );
}
