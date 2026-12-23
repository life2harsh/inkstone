const { test, expect } = require('@playwright/test');

async function resetWorkspace(page) {
  page.__browserErrors = [];
  page.on('pageerror', error => page.__browserErrors.push(error.message));
  await page.goto('/?local=1');
  await expect(page.locator('.explorer-new-btn')).toBeAttached();
  await page.evaluate(async () => {
    const names = (await indexedDB.databases()).map(db => db.name).filter(Boolean);
    await Promise.all(names.map(name => new Promise(resolve => {
      const request = indexedDB.deleteDatabase(name);
      request.onsuccess = request.onerror = request.onblocked = resolve;
    })));
  });
  await page.reload();
  await expect(page.locator('.explorer-new-btn')).toBeAttached();
}

async function openSidebar(page) {
  const toggle = page.locator('.sidebar-toggle-btn');
  await expect(page.locator('.app-container')).toBeVisible();
  if (await toggle.isVisible() && !/sidebar-open/.test(await page.locator('.app-container').getAttribute('class'))) {
    await toggle.click();
  }
  await expect(page.locator('.sidebar')).toBeVisible();
}

async function closeSidebar(page) {
  const toggle = page.locator('.sidebar-toggle-btn');
  if (await toggle.isVisible() && /sidebar-open/.test(await page.locator('.app-container').getAttribute('class'))) {
    await toggle.click();
  }
}

async function activeDoc(page) {
  return page.evaluate(async () => {
    const module = await import('/pkg/inkstone_web.js');
    return JSON.parse(module.active_document_json_for_test?.() ?? '{}');
  });
}

async function items(page) {
  return Object.values((await activeDoc(page)).items ?? {});
}

async function saved(page) {
  await expect.poll(() => page.evaluate(async () => {
    const module = await import('/pkg/inkstone_web.js');
    return module.has_unsaved_edits_for_test();
  })).toBe(false);
}

async function tool(page, name) {
  await page.locator(`.ink-dock-btn[data-tool="${name}"]`).click();
  await expect(page.locator(`.ink-dock-btn[data-tool="${name}"]`)).toHaveClass(/active/);
}

async function center(locator) {
  const box = await locator.boundingBox();
  return [box.x + box.width / 2, box.y + box.height / 2];
}

test('a board holds stickies and shapes joined by a connector across reloads', async ({ page }) => {
  await resetWorkspace(page);
  await openSidebar(page);
  await page.locator('.explorer-new-board-btn').click();
  await page.locator('.explorer-create-input').fill('Plan');
  await page.locator('.explorer-create-input').press('Enter');
  await expect(page.locator('.breadcrumb')).toHaveText('Plan.md');
  await closeSidebar(page);
  const board = page.locator('.board-host');
  await expect(board).toBeVisible();
  await expect.poll(async () => (await activeDoc(page)).metadata?.kind).toBe('board');
  await expect(page.locator('.page-surface')).toHaveCount(0);

  const box = await board.boundingBox();
  await tool(page, 'sticky');
  await page.mouse.click(box.x + box.width * 0.3, box.y + box.height * 0.35);
  const editor = page.locator('.canvas-editor');
  await expect(editor).toBeFocused();
  await editor.fill('Alpha idea');
  await editor.press('Escape');
  const sticky = page.locator('.canvas-sticky');
  await expect(sticky).toContainText('Alpha idea');

  await tool(page, 'rect');
  await page.mouse.click(box.x + box.width * 0.75, box.y + box.height * 0.6);
  const rect = page.locator('.canvas-rect');
  await expect(rect).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.locator('.canvas-editor')).toHaveCount(0);

  await tool(page, 'connector');
  const [sx, sy] = await center(sticky);
  const [rx, ry] = await center(rect);
  await page.mouse.move(sx, sy);
  await page.mouse.down();
  await page.mouse.move((sx + rx) / 2, (sy + ry) / 2, { steps: 4 });
  await page.mouse.move(rx, ry, { steps: 4 });
  await page.mouse.up();
  await expect(page.locator('.canvas-link')).toHaveCount(1);

  await tool(page, 'select');
  const before = (await items(page)).find(item => item.kind === 'sticky');
  const [mx, my] = await center(sticky);
  await page.mouse.move(mx, my);
  await page.mouse.down();
  await page.mouse.move(mx + 40, my + 30, { steps: 6 });
  await page.mouse.up();
  await expect.poll(async () => (await items(page)).find(item => item.kind === 'sticky').x).not.toBe(before.x);
  const moved = (await items(page)).find(item => item.kind === 'sticky');

  await saved(page);
  await page.reload();
  await openSidebar(page);
  await page.locator('.file-entry[data-path="Plan.md"] .file-select-btn').click();
  await closeSidebar(page);
  await expect(page.locator('.board-host')).toBeVisible();
  await expect(page.locator('.canvas-sticky')).toContainText('Alpha idea');
  await expect(page.locator('.canvas-rect')).toBeVisible();
  await expect(page.locator('.canvas-link')).toHaveCount(1);
  const after = await items(page);
  expect(after.filter(item => item.kind === 'connector')).toHaveLength(1);
  expect(after.find(item => item.kind === 'sticky').x).toBeCloseTo(moved.x, 1);
  expect(page.__browserErrors).toEqual([]);
});

test('a note page takes free-positioned text boxes', async ({ page }) => {
  await resetWorkspace(page);
  await openSidebar(page);
  await page.locator('.explorer-new-btn').click();
  await page.locator('.explorer-create-input').fill('Loose.md');
  await page.locator('.explorer-create-input').press('Enter');
  await expect(page.locator('.breadcrumb')).toHaveText('Loose.md');
  await closeSidebar(page);
  const surface = page.locator('.page-surface');
  await expect(surface).toBeVisible();
  const add = page.locator('.ink-dock-btn[data-page-ink="tray"]');
  await add.click();
  await page.locator('.canvas-tray .ink-dock-btn[data-tool="textbox"]').click();
  await expect(add).toHaveClass(/active/);
  const box = await surface.boundingBox();
  await page.mouse.click(box.x + box.width * 0.6, box.y + 220);
  const editor = page.locator('.canvas-editor');
  await expect(editor).toBeFocused();
  await editor.fill('Margin thought');
  await editor.press('Escape');
  const text = page.locator('.page-canvas .canvas-textbox');
  await expect(text).toContainText('Margin thought');
  const [x, y] = await center(text);
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x - 60, y + 40, { steps: 5 });
  await page.mouse.up();
  await expect.poll(async () => (await items(page))[0]?.y).toBeGreaterThan(150);
  await saved(page);
  expect(page.__browserErrors).toEqual([]);
});

test('shapes are dragged out, resized from any corner, rotated, and arrows drawn freely; undo walks ink and shapes in order', async ({ page }) => {
  await resetWorkspace(page);
  await openSidebar(page);
  await page.locator('.explorer-new-board-btn').click();
  await page.locator('.explorer-create-input').fill('Shapes');
  await page.locator('.explorer-create-input').press('Enter');
  const board = page.locator('.board-host');
  await expect(board).toBeAttached();
  await expect(async () => {
    await closeSidebar(page);
    await page.locator('.ink-pen[data-tool="pen"]').click({ trial: true, timeout: 1000 });
  }).toPass();
  await expect(board).toBeVisible();
  const box = await board.boundingBox();
  const at = (fx, fy) => [box.x + box.width * fx, box.y + box.height * fy];
  const drag = async (from, to) => {
    await page.mouse.move(...from);
    await page.mouse.down();
    await page.mouse.move(...to, { steps: 8 });
    await page.mouse.up();
  };

  await page.locator('.ink-pen[data-tool="pen"]').click();
  await drag(at(0.1, 0.8), at(0.3, 0.85));
  await expect.poll(async () => ((await activeDoc(page)).ink?.stonepen_json.match(/"Stroke":/g) ?? []).length).toBe(1);

  await tool(page, 'rect');
  const [x0, y0] = at(0.3, 0.2);
  await drag([x0, y0], [x0 + 200, y0 + 100]);
  await expect.poll(async () => (await items(page)).filter(i => i.kind === 'rect').length).toBe(1);
  let rect = (await items(page)).find(i => i.kind === 'rect');
  expect(Math.round(rect.w)).toBeGreaterThan(150);
  expect(Math.round(rect.h)).toBeLessThan(rect.w);

  const nw = await page.locator('.canvas-rect .canvas-handle.nw').boundingBox();
  await drag([nw.x + nw.width / 2, nw.y + nw.height / 2], [nw.x - 40, nw.y - 30]);
  await expect.poll(async () => Math.round((await items(page)).find(i => i.kind === 'rect').w)).toBeGreaterThan(Math.round(rect.w) + 20);

  const knob = await page.locator('.canvas-rect .canvas-rotate').boundingBox();
  const shape = await page.locator('.canvas-rect').boundingBox();
  await drag([knob.x + knob.width / 2, knob.y + knob.height / 2], [shape.x + shape.width + 120, shape.y + shape.height / 2]);
  await expect.poll(async () => (await items(page)).find(i => i.kind === 'rect').rot ?? 0).toBeGreaterThan(30);

  await tool(page, 'connector');
  await drag(at(0.6, 0.6), at(0.8, 0.7));
  await expect.poll(async () => (await items(page)).filter(i => i.kind === 'arrow').length).toBe(1);

  await board.focus();
  for (const kind of ['arrow']) {
    await page.keyboard.press('Control+z');
    await expect.poll(async () => (await items(page)).filter(i => i.kind === kind).length).toBe(0);
  }
  await page.keyboard.press('Control+z');
  await page.keyboard.press('Control+z');
  await page.keyboard.press('Control+z');
  await expect.poll(async () => (await items(page)).length).toBe(0);
  await expect.poll(async () => ((await activeDoc(page)).ink?.stonepen_json.match(/"Stroke":/g) ?? []).length).toBe(1);
  await page.keyboard.press('Control+z');
  await expect.poll(async () => ((await activeDoc(page)).ink?.stonepen_json.match(/"Stroke":/g) ?? []).length).toBe(0);
  await page.keyboard.press('Control+Shift+z');
  await expect.poll(async () => ((await activeDoc(page)).ink?.stonepen_json.match(/"Stroke":/g) ?? []).length).toBe(1);
  expect(page.__browserErrors).toEqual([]);
});
