import assert from "node:assert/strict";
import { test } from "node:test";
import { chromium, webkit } from "playwright";
import { withDesktop } from "./fixture.mjs";

const detect = "detect_local_skill_models";
const chat = "chat_with_local_skill_scout";
const model = { id: "fixture", provider: "ollama", provider_label: "Ollama", base_url: "http://localhost:11434", model: "detected" };
const desktop = { width: 1100, height: 720 };

for (const engine of [chromium, webkit]) {
  test(engine.name(), async (suite) => {
    const browser = await engine.launch();
    suite.after(() => browser.close());
    const check = (title, options, run) => suite.test(title, () => withDesktop(browser, options, run));

    for (const size of [{ theme: "light" }, desktop]) {
      await check("library and category menu fit at " + (size.width ?? 800), size, async ({ page, button }) => {
        const count = page.locator('[data-agent-key="all"] .badge');
        assert.equal(await count.innerText(), "2");
        assert.equal(await page.locator(".skill-card").count(), 2);
        assert.ok(await page.locator(".skill-grid-container").evaluate((n) => n.scrollWidth <= n.clientWidth));
        assert.ok(await button("Settings").evaluate((n) => n.getBoundingClientRect().bottom <= innerHeight));
        await page.locator('[data-agent-key="Shared Library"]').click();
        await button("Category Filter").click();
        assert.ok(await page.locator(".category-filter-menu").evaluate((n) => {
          const r = n.getBoundingClientRect();
          return r.left >= document.querySelector("main").getBoundingClientRect().left &&
            r.right <= innerWidth && r.bottom <= innerHeight;
        }));
        await page.keyboard.press("Escape");
        await page.locator(".category-filter-menu").waitFor({ state: "hidden" });
        assert.ok(await button("Category Filter").evaluate((n) => n === document.activeElement));
      });
    }

    await check("GitHub installs preserve the target and editable values on retry", {}, async ({ page, button, calls, settle }) => {
      await button("Install via GitHub").click();
      const url = page.getByLabel("GitHub URL");
      const hint = page.getByLabel("Skill name hint");
      const target = page.getByRole("combobox", { name: /Install to/i });
      const command = "install_skill_from_github";
      const githubUrl = "https://github.com/fixture/demo/tree/master/skills/clip";
      const install = button("Install from GitHub");
      assert.equal(await target.inputValue(), "Shared Library");
      assert.equal(await target.locator('option[value="Bin"]').count(), 0);
      assert.ok(await install.isDisabled());
      await url.fill(githubUrl);
      await hint.fill("  字幕  ");
      await target.selectOption("Codex");
      await install.click();
      await button("Installing...").waitFor();
      for (const control of [url, hint, target, button("Installing...")]) assert.ok(await control.isDisabled());
      assert.deepEqual(await calls(command), [{
        githubUrl, skillName: "字幕", targetAgent: "Codex", marketSource: null, marketUrl: null,
      }]);
      await settle(command, null, true);
      await page.locator(".toast.error").waitFor();
      for (const control of [url, hint, target, install]) assert.ok(await control.isEnabled());
      assert.equal(await url.inputValue(), githubUrl);
      assert.equal(await hint.inputValue(), "  字幕  ");
      assert.equal(await target.inputValue(), "Codex");
      await hint.fill("");
      await install.click();
      await settle(command, "Installed");
      await page.locator(".toast.success").waitFor();
      assert.equal((await calls(command))[1].skillName, null);
      assert.equal(await url.inputValue(), "");
      assert.equal(await hint.inputValue(), "");
      assert.equal(await target.inputValue(), "Codex");
      assert.equal((await calls("scan_skills")).length, 2);
    });

    for (const outcome of ["empty", "error"]) {
      await check("model discovery stops on " + outcome, {}, async ({ page, button, calls, settle }) => {
        await button("AI Install").click();
        await button("Model settings").click();
        await button("Detecting...").waitFor();
        await settle(detect, [], outcome === "error");
        await button("Apply").click();
        await page.locator(".market-error-note").waitFor();
        assert.equal((await calls(detect)).length, 1);
        await button("Model settings").click();
        await button("Detect models").click();
        await settle(detect, [model]);
        await page.waitForFunction(() => document.querySelector('.ai-install-settings-dialog input[type="text"]').value === "detected");
        assert.equal((await calls(detect)).length, 2);
      });
    }

    await check("a slow detector preserves manual configuration and modal focus", {}, async ({ page, button, settle }) => {
      await button("AI Install").click();
      await button("Model settings").click();
      const dialog = page.getByRole("dialog");
      const url = dialog.locator('input[type="url"]');
      const name = dialog.locator('input[type="text"]');
      await url.fill("http://localhost:3030/v1");
      await name.fill("custom");
      await settle(detect, [model]);
      await button("Detect models").waitFor();
      assert.equal(await url.inputValue(), "http://localhost:3030/v1");
      assert.equal(await name.inputValue(), "custom");
      await button("Apply").focus();
      await page.keyboard.press("Tab");
      assert.ok(await dialog.evaluate((n) => n.contains(document.activeElement)));
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "hidden" });
      await page.waitForFunction(() => document.activeElement.textContent.includes("Model settings"));
    });

    await check("a failed follow-up cannot install the preceding answer", desktop, async ({ page, button, settle }) => {
      await button("AI Install").click();
      await settle(detect, [model]);
      const input = page.getByPlaceholder("Message AI Install");
      await input.fill("Find documentation");
      await button("Ask").click();
      await settle(chat, { message: "Example", recommendations: [{
        title: "Example", github_url: "https://github.com/example/demo",
        skill_name: null, reason: "Offline", confidence: 0.9,
      }] });
      const install = button("Install to Shared Library");
      await install.waitFor();
      await input.fill("Find another");
      await button("Ask").click();
      await install.waitFor({ state: "hidden" });
      await settle(chat, null, true);
      await page.locator(".market-error-note").waitFor();
      assert.equal(await install.count(), 0);
    });

    await check("a response from the previous model cannot supply an install button", desktop, async ({ page, button, settle }) => {
      await button("AI Install").click();
      await settle(detect, [model]);
      await page.getByPlaceholder("Message AI Install").fill("Find a skill");
      await button("Ask").click();
      await button("Model settings").click();
      await page.getByRole("dialog").locator('input[type="text"]').fill("another");
      await button("Apply").click();
      await settle(chat, { message: "Stale answer", recommendations: [{
        title: "Old suggestion", github_url: "https://github.com/example/old",
        skill_name: null, reason: "Offline", confidence: 0.9,
      }] });
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      assert.equal(await page.getByText("Stale answer").count(), 0);
      assert.equal(await button("Install to Shared Library").count(), 0);
      await button("Ask").click();
      await settle(chat, { message: "New answer", recommendations: [] });
      await page.getByText("New answer").waitFor();
      assert.equal(await page.getByText("Stale answer").count(), 0);
      assert.equal(await button("Install to Shared Library").count(), 0);
    });

    for (const command of ["scan_skills", "get_agent_targets"]) {
      await check("refresh recovers after a failed " + command, {}, async ({ page, button }) => {
        await page.evaluate((cmd) => { window.mock.failed = cmd; }, command);
        await button("Refresh current page").click();
        await page.locator(".toast.error").waitFor();
        assert.equal(await page.locator(".skill-card").count(), 2);
        await page.evaluate(() => { window.mock.failed = null; });
        await button("Refresh current page").click();
        await page.locator(".toast.success").waitFor();
      });
    }

    await check("unreadable session cannot hide the inventory or be overwritten", { broken: "get_browser_session_state" }, async ({ page, calls }) => {
      await page.locator(".toast.error").waitFor();
      assert.equal(await page.locator(".skill-card").count(), 2);
      await page.getByPlaceholder("Search skills...").fill("Demo");
      await page.waitForTimeout(350); // Beyond the 250ms session-save debounce.
      assert.equal((await calls("save_browser_session_state")).length, 0);
    });

    await check("broken settings can be retried without editing defaults", { broken: "get_app_settings" }, async ({ page, button }) => {
      await page.getByText("Could not open settings").waitFor();
      await page.evaluate(() => { window.mock.failed = null; });
      await button("Retry").click();
      await page.locator(".skill-card").first().waitFor();
    });

    await check("invalid folder suggestions wait for a deliberate save", { broken: "invalid_folder" }, async ({ page, button, calls }) => {
      const alert = page.getByRole("alert");
      assert.match(await alert.innerText(), /Invalid Bin path/);
      assert.equal((await calls("save_app_settings")).length, 0);
      assert.equal((await calls("reconcile_shared_library_targets")).length, 0);
      assert.equal(await button("Cancel").isDisabled(), true);
      await button("Save Settings").click();
      await alert.waitFor({ state: "detached" });
      assert.equal((await calls("save_app_settings")).length, 1);
      assert.equal((await calls("scan_skills")).length, 2);
      await page.locator('[data-agent-key="all"]').click();
      assert.equal(await page.locator(".skill-card").count(), 2);
    });

    for (const action of ["filter", "escape", "blur", "leave"]) {
      await check("drag to Bin with " + action, desktop, async ({ page, calls }) => {
        const rows = page.locator(".skill-card");
        await rows.nth(0).click({ modifiers: ["Shift"] });
        await rows.nth(1).click({ modifiers: ["Shift"] });
        assert.equal(await page.locator(".multi-selected").count(), 2);
        if (action === "filter") {
          await page.getByPlaceholder("Search skills...").fill("Demo");
          await rows.nth(1).waitFor({ state: "detached" });
        }
        const card = await rows.first().boundingBox();
        const bin = await page.locator('[data-agent-key="Bin"]').boundingBox();
        await page.mouse.move(card.x + 24, card.y + 24);
        await page.mouse.down();
        await page.mouse.move(bin.x + 10, bin.y + 10, { steps: 5 });
        await page.locator('[data-agent-key="Bin"].drag-over').waitFor();
        if (action === "escape") await page.keyboard.press("Escape");
        if (action === "blur") await page.evaluate(() => window.dispatchEvent(new Event("blur")));
        if (action === "leave") {
          await page.evaluate(() => window.dispatchEvent(new MouseEvent("mouseup", { clientX: 500, clientY: 20 })));
        }
        await page.mouse.up();
        await page.locator(".drag-over").waitFor({ state: "hidden" });
        const messages = (await calls("plugin:dialog|message")).map((args) => args.message);
        assert.deepEqual(messages, action === "filter" ? ["Move 1 skill to Bin?"] : []);
        await rows.first().click();
        await page.locator(".skill-flow-workspace").waitFor();
      });
    }

    for (const [target, command, batch] of [
      ["Bin", "move_skill_to_bin", "partial"],
      ["Bin", "move_skill_to_bin", "failed"],
      ["Bin", "move_skill_to_bin", "successful"],
      ["Cursor", "batch_migrate_skills", "partial"],
      ["Cursor", "batch_migrate_skills", "successful"],
      ["data-analysis", "move_shared_skill_to_category", "partial"],
      ["data-analysis", "move_shared_skill_to_category", "successful"],
    ]) {
      await check(target + " reports the results of a " + batch + " move", { ...desktop, batch }, async ({ page, calls }) => {
        await page.locator('[data-agent-key="Shared Library"]').click();
        const rows = page.locator(".skill-card");
        const demo = rows.filter({ hasText: "Demo" });
        await demo.click({ modifiers: ["Shift"] });
        await rows.filter({ hasText: "Another" }).click({ modifiers: ["Shift"] });
        assert.equal(await page.locator(".multi-selected").count(), 2);
        const item = await demo.boundingBox();
        const selector = target === "data-analysis"
          ? '[data-drop-target="shared-category:data-analysis"]'
          : '[data-agent-key="' + target + '"]';
        const dest = await page.locator(selector).boundingBox();
        await page.mouse.move(item.x + 12, item.y + 16);
        await page.mouse.down();
        await page.mouse.move(dest.x + 10, dest.y + 10, { steps: 6 });
        await page.locator(selector + ".drag-over").waitFor();
        await page.mouse.up();
        await page.locator(".toast").waitFor();
        const message = await page.locator(".toast").innerText();
        assert.equal((await calls("plugin:dialog|message")).length, 1);
        assert.equal((await calls(command)).length, target === "Cursor" ? 1 : 2);
        assert.equal((await calls("scan_skills")).length, 2);
        if (batch === "successful") {
          assert.match(message, /Moved 2 skills/);
          assert.equal(await page.locator(".toast.success").count(), 1);
          assert.equal(await page.locator(".multi-selected").count(), 0);
          assert.equal(await rows.count(), target === "data-analysis" ? 3 : 1);
          return;
        }
        assert.match(message, batch === "partial" ? /1 of 2/ : /0 of 2/);
        assert.match(message, /Demo.*Magpie/);
        assert.equal(await page.locator(".toast.error").count(), 1);
        assert.equal(await page.locator(".multi-selected").count(), batch === "partial" ? 1 : 2);
        assert.match(await demo.getAttribute("class"), /multi-selected/);
      });
    }

    await check("a generated outline keeps its last line without mounting 5,000 cards", {}, async ({ page }) => {
      await page.evaluate(() => {
        window.mock.instructions = Array.from({ length: 5000 }, (_, i) =>
          "# Shot " + i + "\nReview 字幕 " + i).join("\n");
      });
      await page.locator(".skill-card").first().click();
      const dialog = page.getByRole("dialog");
      await dialog.getByText("Full instructions").waitFor();
      const body = dialog.locator(".skill-flow-node--content pre");
      assert.ok(await body.evaluate((node) => {
        if (node.textContent !== window.mock.instructions) return false;
        node.scrollTop = node.scrollHeight;
        return node.scrollTop > 0 && node.scrollHeight - node.scrollTop <= node.clientHeight + 1;
      }));
      assert.equal(await dialog.locator(".skill-flow-node--content").count(), 1);
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "hidden" });
    });

    for (const failed of ["read_skill_content", "list_skill_files"]) {
      await check("one failed detail read keeps the other pane " + failed, desktop, async ({ page }) => {
        await page.evaluate((cmd) => { window.mock.failed = cmd; }, failed);
        const row = page.locator(".skill-card").first();
        await row.click();
        const dialog = page.getByRole("dialog");
        await dialog.locator(".skill-flow-node").first().waitFor();
        const alert = dialog.getByRole("alert");
        assert.ok(await alert.isVisible());
        if (failed === "list_skill_files") {
          assert.match(await alert.innerText(), /files/i);
          await dialog.getByText("Offline fixture.").waitFor();
        } else {
          assert.match(await alert.innerText(), /SKILL.md/);
          await dialog.locator(".skill-flow-attachment pre").waitFor();
        }
        await page.keyboard.press("Escape");
        await page.evaluate(() => { window.mock.failed = null; });
        await row.click();
        await dialog.getByText("Offline fixture.").waitFor();
        await dialog.locator(".skill-flow-attachment pre").waitFor();
        assert.equal(await alert.count(), 0);
      });
    }

    await check("managed registrations allow inspection without removal", { managed: true }, async ({ page, button, calls }) => {
      await page.locator('[data-agent-key="Codex"]').click();
      const row = page.locator(".skill-card").first();
      await row.click({ button: "right" });
      await page.getByText("Open Details").waitFor();
      assert.equal(await page.getByText("Move to Bin").count(), 0);
      await page.getByText("Open Details").click();
      const dialog = page.getByRole("dialog");
      await dialog.locator(".skill-flow-node").first().waitFor();
      assert.ok(await dialog.getByText("Managed by Magpie").isVisible());
      assert.equal(await button("Move to Bin").count(), 0);
      await page.keyboard.press("Escape");
      const card = await row.boundingBox();
      const bin = await page.locator('[data-agent-key="Bin"]').boundingBox();
      await page.mouse.move(card.x + 20, card.y + 20);
      await page.mouse.down();
      await page.mouse.move(bin.x + 10, bin.y + 10, { steps: 5 });
      await page.mouse.up();
      assert.match(await page.locator(".toast.error").innerText(), /Magpie/);
      assert.equal((await calls("plugin:dialog|message")).length, 0);
      assert.equal((await calls("move_skill_to_bin")).length, 0);
    });

    await check("delayed removal is single-shot and errors are visible inside the dialog", { batch: "pending" }, async ({ page, button, calls, settle }) => {
      const row = page.locator(".skill-card").filter({ hasText: "Demo" });
      const removal = "move_skill_to_bin";
      await row.click();
      const remove = button("Move to Bin");
      await remove.click();
      await page.waitForFunction((cmd) => Boolean(window.mock.pending[cmd]), removal);
      assert.ok(await remove.isDisabled());
      await settle(removal, null, true);
      const dialog = page.getByRole("dialog");
      const warning = dialog.getByRole("alert");
      assert.match(await warning.innerText(), /Unavailable/);
      assert.equal((await calls(removal)).length, 1);
      assert.ok(await remove.isEnabled());
      await remove.click();
      await page.keyboard.press("Escape");
      await page.locator(".skill-card").filter({ hasText: "Another" }).click();
      await settle(removal, "Done");
      await page.waitForFunction(() => window.mock.calls.filter(([cmd]) => cmd === "scan_skills").length === 2);
      assert.equal(await dialog.locator("h3").innerText(), "Another");
      assert.equal(await warning.count(), 0);
      assert.equal((await calls(removal)).length, 2);
    });

    for (const file of ["test.png", "sample.html", "large.md"]) {
      await check("keyboard open, preview and close " + file, { ...desktop, file }, async ({ page, calls }) => {
        const row = page.locator(".skill-card").first();
        await row.focus();
        await page.keyboard.press("Enter");
        const dialog = page.getByRole("dialog");
        await dialog.waitFor();
        assert.ok(await dialog.evaluate((n) => n.contains(document.activeElement)));
        if (file === "test.png") {
          await page.waitForFunction(() => document.querySelector(".skill-flow-file-preview-image")?.naturalWidth === 1);
          assert.equal(await page.evaluate(() => window.mock.urls.size), 1);
        } else if (file === "sample.html") {
          assert.equal(await page.locator(".skill-flow-attachment pre").textContent(), "<b>Sample 文字</b>");
          assert.equal(await page.locator(".skill-flow-attachment b, .skill-flow-attachment iframe").count(), 0);
        } else {
          await page.getByText("Too large to preview").waitFor();
          assert.equal(await page.locator(".skill-flow-attachment button").innerText(), "Reveal");
        }
        assert.equal((await calls("read_skill_preview")).length, 1);
        await page.keyboard.press("Escape");
        await dialog.waitFor({ state: "hidden" });
        await page.waitForFunction(() => window.mock.urls.size === 0);
        assert.ok(await row.evaluate((n) => n === document.activeElement));
      });
    }
  });
}
