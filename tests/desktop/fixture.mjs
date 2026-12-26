// Every native command is mocked. No skill folders, models or network services are used.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { resolve, sep } from "node:path";

const dist = resolve("dist");

function mockDesktop({ theme, broken, file, batch, managed }) {
  const rows = ["Shared Library", "Claude Code", "Codex", "Bin"].map((agent) => ({
    agent,
    name: agent === "Bin" ? "Removed" : "Demo",
    description: "Turn notes into documentation.",
    path: "/fixture/" + agent + "/demo",
    canonical_path: agent === "Bin" ? "/bin/demo" : "/shared/demo",
    is_symlink: ["Claude Code", "Codex"].includes(agent),
    managed_by_magpie: Boolean(managed) && agent === "Codex",
    category: null,
    category_assignment_mode: null,
    category_confidence: null,
    category_classified_at: null,
    version: null,
    source: null,
  }));
  rows.push({ ...rows[0], name: "Another", path: "/shared/other", canonical_path: "/shared/other" });
  if (batch) {
    rows.push({ ...rows[0], name: "Archive", path: "/shared/data/archive", canonical_path: "/shared/data/archive", category: "data-analysis" });
  }
  function move(path, destination, category = null) {
    const item = rows.find((row) => row.path === path);
    if (!batch || !item) throw new Error("Unexpected transfer");
    if (batch === "failed" || (batch === "partial" && item.name === "Demo")) throw new Error("Item is managed by Magpie");
    const next = "/" + destination + "/" + item.name;
    rows[rows.indexOf(item)] = { ...item, path: next, canonical_path: next, agent: destination, category };
    return "Moved";
  }
  const settings = {
    shared_library_path: "/shared", bin_path: "/bin", theme_mode: theme,
    reduce_motion: true, categorization_enabled: false, categorization_base_url: "",
    categorization_model: "", categorization_api_key: "", categorization_confidence_threshold: 0.8,
    startup_view: "all", startup_status_filter: "all", restore_last_session: Boolean(broken),
    confirm_before_uninstall: true, confirm_before_batch_migrate: true, show_drag_debug_overlay: false,
  };
  const mock = { calls: [], pending: {}, failed: broken, unexpected: [], urls: new Set() };
  window.mock = mock;
  const create = URL.createObjectURL.bind(URL);
  const revoke = URL.revokeObjectURL.bind(URL);
  URL.createObjectURL = (blob) => {
    const url = create(blob);
    mock.urls.add(url);
    return url;
  };
  URL.revokeObjectURL = (url) => {
    mock.urls.delete(url);
    return revoke(url);
  };

  window.__TAURI_INTERNALS__ = {
    async invoke(command, args) {
      mock.calls.push([command, args]);
      if (mock.failed === command) throw new Error("Unavailable " + command);
      switch (command) {
        case "scan_skills":
          if (mock.failed === "invalid_folder") throw new Error("Invalid Bin path");
          return rows.map((row) => ({ ...row }));
        case "get_agent_targets": return rows.slice(0, -1).map(({ agent, path }) => ({ name: agent, path, exists: true }));
        case "get_app_settings": return mock.failed === "invalid_folder"
          ? { ...settings, folder_warning: "Invalid Bin path. Review the suggested folders and save to resume scanning." }
          : settings;
        case "get_default_app_settings": return settings;
        case "save_app_settings": {
          mock.failed = null;
          const { folder_warning, ...saved } = args.settingsPayload;
          return saved;
        }
        case "get_browser_session_state": return { filter: "all", search: "", status_filter: "all" };
        case "get_app_info": return { product_name: "Skill Gate", version: "1.0.0", settings_path: "/settings.json", session_path: "/session.json" };
        case "read_skill_content": return mock.instructions ?? "# Demo\n\nOffline fixture.";
        case "list_skill_files": return ["SKILL.md", file];
        case "read_skill_preview":
          if (args.relativePath === "large.md") throw new Error("Too large to preview");
          if (args.relativePath.endsWith(".png")) {
            const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
            return Uint8Array.from(atob(png), (c) => c.charCodeAt(0)).buffer;
          }
          return new TextEncoder().encode("<b>Sample 文字</b>").buffer;
        case "plugin:dialog|message": return batch ? "Ok" : "Cancel";
        case "move_skill_to_bin":
          if (batch === "pending") {
            return new Promise((resolve, reject) => {
              mock.pending[command] = { resolve, reject };
            });
          }
          return move(args.skillPath, "Bin");
        case "move_shared_skill_to_category": return move(args.skillPath, "Shared Library", args.categorySlug);
        case "batch_migrate_skills": {
          const report = { succeeded: [], failures: [] };
          for (const skill of args.skills) {
            try {
              move(skill.path, args.targetAgent);
              report.succeeded.push(skill.path);
            } catch (error) {
              report.failures.push({ path: skill.path, name: skill.name, error: String(error) });
            }
          }
          return report;
        }
        case "detect_local_skill_models":
        case "chat_with_local_skill_scout":
        case "install_skill_from_github":
          return new Promise((resolve, reject) => {
            mock.pending[command] = { resolve, reject };
          });
        default:
          mock.unexpected.push(command);
          throw new Error("Unexpected command " + command);
      }
    },
  };
}

export async function withDesktop(browser, options, run) {
  const { width = 800, height = 500, theme = "dark", broken = null, file = "notes.md" } = options;
  const context = await browser.newContext({ viewport: { width, height }, colorScheme: theme, serviceWorkers: "block" });
  const errors = [];
  try {
    await context.route("**/*", async (route) => {
      const url = new URL(route.request().url());
      if (url.origin !== "http://skill.test") {
        errors.push("External request " + url.hostname);
        return route.abort();
      }
      if (url.protocol === "blob:") return route.continue();
      const path = resolve(dist, url.pathname === "/" ? "index.html" : url.pathname.slice(1));
      if (!path.startsWith(dist + sep) || !existsSync(path)) {
        errors.push("Missing packaged resource " + url.pathname);
        return route.abort();
      }
      return route.fulfill({ path });
    });
    const page = await context.newPage();
    page.setDefaultTimeout(5000);
    page.on("pageerror", (error) => errors.push(error.message));
    await page.addInitScript(mockDesktop, { theme, broken, file, batch: options.batch, managed: options.managed });
    await page.goto("http://skill.test/");
    await page.locator(".loading-container").waitFor({ state: "hidden" });
    const button = (name) => page.getByRole("button", { name, exact: true });
    const calls = (name) => page.evaluate((key) => window.mock.calls.filter(([cmd]) => cmd === key).map(([, args]) => args), name);
    const settle = async (name, result, fail = false) => {
      await page.waitForFunction((key) => Boolean(window.mock.pending[key]), name);
      await page.evaluate(([key, result, fail]) => {
        const pending = window.mock.pending[key];
        delete window.mock.pending[key];
        if (fail) pending.reject("Unavailable " + key);
        else pending.resolve(result);
      }, [name, result, fail]);
    };
    await run({ page, button, calls, settle });
    assert.deepEqual(await page.evaluate(() => window.mock.unexpected), []);
    assert.deepEqual(errors, []);
  } finally {
    await context.close();
  }
}
