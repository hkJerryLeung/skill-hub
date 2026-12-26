import { describe, expect, it } from "vitest";
import {
  buildSkillFlowGraph,
  extractSkillFlowSections,
  stripSkillFrontmatter,
} from "./skillFlowPresentation";
import type { SkillInfo } from "./skillTypes";

const baseSkill: SkillInfo = {
  name: "planning",
  description: "Turns a rough feature idea into an implementation plan.",
  agent: "Shared Library",
  path: "/skills/planning",
  canonical_path: "/skills/planning",
  is_symlink: false,
  source: "local",
  category: "development",
  category_assignment_mode: "manual",
  category_confidence: 1,
  category_classified_at: null,
  version: null,
};

describe("stripSkillFrontmatter", () => {
  it("removes leading YAML frontmatter without removing body delimiters", () => {
    const raw = [
      "---",
      "name: planning",
      "description: Plan work",
      "---",
      "",
      "# Overview",
      "Use this before implementation.",
      "",
      "---",
      "Keep this divider.",
    ].join("\n");

    expect(stripSkillFrontmatter(raw)).toBe(
      "# Overview\nUse this before implementation.\n\n---\nKeep this divider.",
    );
  });
});

describe("extractSkillFlowSections", () => {
  it("keeps all instructions in one readable card for exceptionally long outlines", () => {
    const raw = Array.from({ length: 5000 }, (_, i) => "# Clip " + i + "\nCut notes " + i).join("\n");
    const sections = extractSkillFlowSections(raw);
    expect(sections).toHaveLength(1);
    expect(sections[0].body).toBe(raw);
  });

  it("preserves interior whitespace between lines of a long section", () => {
    const padding = "\n".repeat(4000);
    const raw = "   \n# Notes\nFirst" + padding + "Last\n\n";
    expect(extractSkillFlowSections(raw)[0].body).toBe("First" + padding + "Last");
  });

  it("turns markdown headings and special workflow blocks into ordered sections", () => {
    const raw = [
      "---",
      "name: planning",
      "---",
      "# Overview",
      "Use this before implementation.",
      "## Checklist",
      "1. Explore context",
      "2. Write plan",
      "<HARD-GATE>",
      "Do not write code before approval.",
      "</HARD-GATE>",
      "## Process Flow",
      "```dot",
      "digraph { A -> B }",
      "```",
    ].join("\n");

    expect(extractSkillFlowSections(raw)).toEqual([
      {
        id: "section-overview",
        title: "Overview",
        kind: "content",
        body: "Use this before implementation.",
      },
      {
        id: "section-checklist",
        title: "Checklist",
        kind: "checklist",
        body: "1. Explore context\n2. Write plan",
      },
      {
        id: "section-hard-gate",
        title: "HARD-GATE",
        kind: "gate",
        body: "Do not write code before approval.",
      },
      {
        id: "section-process-flow",
        title: "Process Flow",
        kind: "flow",
        body: "```dot\ndigraph { A -> B }\n```",
      },
    ]);
  });
});

describe("buildSkillFlowGraph", () => {
  it("keeps overlapping references and duplicate filenames on the first matching section", () => {
    const files = Array.from({ length: 300 }, (_, i) => "refs/long-common-prefix-section-" + i + ".md");
    files.push("氣", "相片/字幕.png", "圖庫/字幕.png", "圖庫/字幕.png.txt", "photo.webp", "to.webp", "🖥️.md");
    const raw = [
      "# Introduction", "Opening notes. ".repeat(512),
      "# First", "LONG-COMMON-PREFIX-SECTION-99.MD is next. 字幕.PNG.txt 🖥️.md",
      "# Second", "PHOTO.webp and refs/long-common-prefix-section-99.md. 空氣",
      "# Third", "字幕.png. " + "文字".repeat(150),
    ].join("\n");
    const sections = extractSkillFlowSections(raw);
    const graph = buildSkillFlowGraph({ skill: baseSkill, skillContent: raw, skillFiles: files });
    const connections = new Map(graph.edges.map((edge) => [edge.target, edge.source]));
    const attachments = graph.nodes.filter((node) => node.file);
    expect(attachments).toHaveLength(files.length);
    for (const node of attachments) {
      const label = node.file!.label.toLowerCase();
      const first = sections.find(({ body }) => body.toLowerCase().includes(label));
      expect(connections.get(node.id)).toBe((first ?? sections[0]).id);
    }
  });

  it("keeps stable IDs for repeated headings and links files to the first matching section", () => {
    const graph = buildSkillFlowGraph({
      skill: baseSkill,
      skillContent: [
        "# Content", "Start",
        "# Content 2", "Read EXAMPLE.MD",
        "# 說明", "Read refs/example.md",
        "# 說明", "Finish",
      ].join("\n"),
      skillFiles: ["refs/example.md", "手冊.md", "相片.md", "md-2", "中文.md"],
    });
    expect(graph.nodes.map((node) => node.id)).toEqual([
      "section-content", "section-content-2", "section-content-3", "section-content-4",
      "file-refs-example-md", "file-md", "file-md-2", "file-md-2-2", "file-md-3",
    ]);
    expect(graph.edges.find((edge) => edge.target === "file-refs-example-md")?.source)
      .toBe("section-content-2");
  });

  it("creates a readable node sequence from skill metadata and content", () => {
    const graph = buildSkillFlowGraph({
      skill: baseSkill,
      skillContent:
        [
          "# Overview",
          "Start here. See references/patterns.md.",
          "## Checklist",
          "1. Read assets/checklist.png.",
          "2. Run docs/runbook.pdf.",
        ].join("\n"),
      skillFiles: [
        "📄 SKILL.md",
        "📄 references/patterns.md",
        "📄 assets/checklist.png",
        "📄 docs/runbook.pdf",
        "📄 extras/logo.png",
      ],
    });

    expect(graph.nodes.map((node) => [node.id, node.kind, node.title])).toEqual([
      ["section-overview", "content", "Overview"],
      ["section-checklist", "checklist", "Checklist"],
      ["file-references-patterns-md", "file", "patterns.md"],
      ["file-assets-checklist-png", "file", "checklist.png"],
      ["file-docs-runbook-pdf", "file", "runbook.pdf"],
      ["file-extras-logo-png", "file", "logo.png"],
    ]);
    expect(graph.edges.map((edge) => [edge.source, edge.target])).toEqual([
      ["section-overview", "section-checklist"],
      ["section-overview", "file-references-patterns-md"],
      ["section-checklist", "file-assets-checklist-png"],
      ["section-checklist", "file-docs-runbook-pdf"],
      ["section-overview", "file-extras-logo-png"],
    ]);
    expect(
      graph.edges.map((edge) => [
        edge.id,
        edge.sourceHandle,
        edge.targetHandle,
      ]),
    ).toEqual([
      ["section-overview-section-checklist", "main-source", "main-target"],
      ["section-overview-file-references-patterns-md", "branch-source", "branch-target"],
      ["section-checklist-file-assets-checklist-png", "branch-source", "branch-target"],
      ["section-checklist-file-docs-runbook-pdf", "branch-source", "branch-target"],
      ["section-overview-file-extras-logo-png", "branch-source", "branch-target"],
    ]);
    expect(graph.nodes.find((node) => node.id === "file-assets-checklist-png")?.file).toMatchObject({
      relativePath: "assets/checklist.png",
      kind: "image",
    });
    expect(graph.nodes.find((node) => node.id === "file-references-patterns-md")?.file).toMatchObject({
      relativePath: "references/patterns.md",
      kind: "text",
    });
    expect(graph.nodes.find((node) => node.id === "file-docs-runbook-pdf")?.file).toMatchObject({
      relativePath: "docs/runbook.pdf",
      kind: "document",
    });
    expect(graph.nodes.find((node) => node.id === "file-references-patterns-md")?.position).toEqual({
      x: 640,
      y: 940,
    });
    expect(graph.nodes.find((node) => node.id === "file-extras-logo-png")?.position).toEqual({
      x: 640,
      y: 1760,
    });
    expect(graph.nodes.find((node) => node.id === "file-assets-checklist-png")?.position).toEqual({
      x: 1360,
      y: 940,
    });
    expect(graph.nodes.find((node) => node.id === "file-docs-runbook-pdf")?.position).toEqual({
      x: 1360,
      y: 1760,
    });
  });

  it("adds supported document files as branch nodes without listing SKILL.md", () => {
    const graph = buildSkillFlowGraph({
      skill: baseSkill,
      skillContent: "# References\nRead the attached guide.",
      skillFiles: ["SKILL.md", "guide.pdf", "notes.docx"],
    });

    expect(graph.nodes.map((node) => node.id)).not.toContain("file-skill-md");
    expect(graph.nodes.find((node) => node.id === "file-guide-pdf")?.file).toMatchObject({
      relativePath: "guide.pdf",
      kind: "document",
    });
    expect(graph.nodes.find((node) => node.id === "file-notes-docx")?.file).toMatchObject({
      relativePath: "notes.docx",
      kind: "document",
    });
  });

  it("lays out the default node sequence from left to right", () => {
    const graph = buildSkillFlowGraph({
      skill: baseSkill,
      skillContent: "# Overview\nStart here.\n## Checklist\n1. Read\n2. Run",
      skillFiles: ["SKILL.md"],
    });

    const positions = graph.nodes
      .filter((node) => node.kind !== "file")
      .map((node) => node.position);

    expect(new Set(positions.map((position) => position.y)).size).toBe(1);
    expect(positions.map((position) => position.x)).toEqual([80, 800]);
  });

  it("uses the skill overview as a fallback when SKILL.md has no body sections", () => {
    const graph = buildSkillFlowGraph({
      skill: baseSkill,
      skillContent: "",
      skillFiles: ["asset.png"],
    });

    expect(graph.nodes.map((node) => [node.id, node.kind, node.title])).toEqual([
      ["skill-overview", "overview", "planning"],
      ["file-asset-png", "file", "asset.png"],
    ]);
    expect(graph.edges.map((edge) => [edge.source, edge.target])).toEqual([
      ["skill-overview", "file-asset-png"],
    ]);
    expect(graph.edges.map((edge) => [edge.sourceHandle, edge.targetHandle])).toEqual([
      ["branch-source", "branch-target"],
    ]);
  });
});
