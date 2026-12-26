import assert from "node:assert/strict";
import { buildSkillFlowGraph } from "../src/lib/skillFlowPresentation.ts";

// Native IPC tests exercise inventory lookup, recursive directory traversal
// and visibility. Check the actual handoff to the graph on both platforms.
const graph = buildSkillFlowGraph({
  skill: { name: "Editor", agent: "Codex", description: "Use the editing notes" },
  skillContent: "# Overview\nRead this first.\n# Images\nSee docs/字幕/logo.png",
  skillFiles: [
    "📄 SKILL.md",
    "📁 docs",
    "📄 docs/字幕/logo.png",
    "📄 scripts\\helpers\\convert.py",
    "📄 notes.md",
  ],
});
const files = graph.nodes.filter(({ file }) => file);
assert.deepEqual(files.map(({ file }) => file.relativePath), [
  "docs/字幕/logo.png",
  "scripts/helpers/convert.py",
  "notes.md",
]);
assert.deepEqual(files.map(({ file }) => file.kind), ["image", "code", "text"]);
assert.deepEqual(files.map(({ id }) => graph.edges.find(({ target }) => target === id).source),
  ["section-images", "section-overview", "section-overview"]);

console.log("skillFileListing test passed");
