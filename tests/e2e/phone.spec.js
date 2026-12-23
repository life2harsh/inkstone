const { test, expect } = require('@playwright/test');

test.use({ viewport: { width: 390, height: 780 } });

test('phone layout keeps the drawer, dock and settings tab in reach', async ({ page }) => {
  await page.goto('/?local=1');
  const toggle = page.locator('.sidebar-toggle-btn');
  const app = page.locator('.app-container');
  await toggle.click();
  await page.locator('.explorer-new-btn').click();
  await page.locator('.explorer-create-input').fill('Phone.md');
  await page.locator('.explorer-create-input').press('Enter');
  await expect(page.locator('.page-surface')).toBeVisible();
  const dock = page.locator('.ink-dock');
  await expect(dock).toBeVisible();
  const box = await dock.boundingBox();
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(Math.abs(box.x + box.width / 2 - 195)).toBeLessThanOrEqual(2);
  expect(box.x + box.width).toBeLessThanOrEqual(390);

  await expect.poll(() => page.evaluate(async () =>
    (await import('/pkg/inkstone_web.js')).has_unsaved_edits_for_test())).toBe(false);
  await page.reload();
  await page.evaluate(() => new Promise(resolve => {
    const open = () => {
      const button = document.querySelector('.sidebar-toggle-btn');
      if (!button) return requestAnimationFrame(open);
      button.click();
      resolve();
    };
    open();
  }));
  await expect(page.locator('.page-surface')).toBeAttached();
  await page.waitForTimeout(500);
  await expect(app).toHaveClass(/sidebar-open/);

  await page.locator('.settings-open-btn').click();
  const tabs = page.locator('.settings-category');
  await tabs.last().click();
  await expect(page.locator('.settings-category.active')).toBeInViewport({ ratio: 0.9 });
  await tabs.first().click();
  await expect(page.locator('.settings-category.active')).toBeInViewport({ ratio: 0.9 });
});
