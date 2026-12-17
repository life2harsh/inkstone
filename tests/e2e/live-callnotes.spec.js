const { test, expect } = require('@playwright/test');
const password = 'stranger correct horse battery staple';
test.skip(!process.env.SETUP_URL, 'needs a live server with a master key and a fresh owner-setup link');
test.setTimeout(120_000);
test('an app token files a call note into a connected vault', async ({ page, request }) => {
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.goto(process.env.SETUP_URL);
  await page.locator('.owner-password').fill(password);
  await page.locator('.owner-password-confirmation').fill(password);
  await page.getByRole('button', { name: 'Continue' }).click();
  await page.locator('.recovery-confirmation').check();
  await page.locator('.onboarding-finish-btn').click();
  await page.locator('.vault-access-choice[data-protection="connected"]').click();
  await expect(page.locator('.explorer-new-btn')).toBeAttached({ timeout: 30_000 });
  await page.locator('.settings-open-btn').click();
  await page.locator('[data-settings-category="Sharing"]').click();
  await page.locator('.vault-token-btn').click();
  const token = await page.locator('.vault-token').inputValue();
  expect(token).toMatch(/^ink_/);
  const sent = await request.post('/api/notes', {
    headers: { authorization: `Bearer ${token}` },
    data: { folder: 'Calls', markdown: '# Standup with Riya\n## TL;DR\nShip the board fixes on Friday.\n## Work to be done\n- [ ] **Me**: deploy' },
  });
  expect(sent.status()).toBe(200);
  expect((await sent.json()).path).toBe('Calls/Standup with Riya.md');
  await page.reload();
  await expect(page.locator('.explorer-new-btn')).toBeAttached({ timeout: 30_000 });
  const toggle = page.locator('.sidebar-toggle-btn');
  if (await toggle.isVisible() && !/sidebar-open/.test(await page.locator('.app-container').getAttribute('class'))) await toggle.click();
  const folder = page.getByText('Calls', { exact: true }).first();
  await expect(folder).toBeVisible({ timeout: 20_000 });
  await folder.click();
  await page.getByText('Standup with Riya.md', { exact: true }).first().click();
  await expect(page.locator('.page-surface')).toContainText('Ship the board fixes on Friday.', { timeout: 20_000 });
  await page.screenshot({ path: test.info().outputPath('call-note.png') });
  await page.locator('.page-surface').click();
  await page.keyboard.press('Control+End');
  await page.keyboard.type(' Done.');
  await page.waitForTimeout(1500);
  await page.reload();
  await expect(page.locator('.page-surface')).toContainText('Done.', { timeout: 30_000 });
  expect(errors).toEqual([]);
});
