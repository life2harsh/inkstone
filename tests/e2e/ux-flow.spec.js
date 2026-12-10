const { test, expect } = require('@playwright/test');
const path = require('node:path');

const setupUrl = process.env.INKSTONE_UX_SETUP_URL;
const phase = process.env.UX_PHASE || 'after';
const shots = path.join(__dirname, '..', '..', 'docs', 'ux', 'screens');
const ownerEmail = 'owner@example.test';
const password = 'owner correct horse battery staple';
const viewports = { desktop: { width: 1280, height: 800 }, mobile: { width: 390, height: 780 } };

async function shot(page, name) {
  await page.waitForTimeout(400);
  await page.screenshot({ path: path.join(shots, `${phase}-${name}.png`) });
}

async function open(browser, kind) {
  const context = await browser.newContext({ viewport: viewports[kind], isMobile: kind === 'mobile', hasTouch: kind === 'mobile' });
  return context.newPage();
}

async function submitWithRecovery(page, button, name) {
  await page.getByRole('button', { name: button }).click();
  const confirmation = page.locator('.recovery-confirmation');
  await expect(confirmation.or(page.locator('.explorer-new-btn'))).toBeAttached({ timeout: 20_000 });
  if (await confirmation.isVisible()) {
    await shot(page, name);
    await confirmation.check();
    const vault = page.locator('.first-vault-name');
    if (await vault.isVisible()) await vault.fill(name.startsWith('desktop') ? 'Research' : 'Personal');
    const finish = page.locator('.onboarding-finish-btn');
    await ((await finish.count()) ? finish : page.getByRole('button', { name: button })).click();
  }
}

async function sidebar(page) {
  const toggle = page.locator('.sidebar-toggle-btn');
  if (await toggle.isVisible() && !/sidebar-open/.test(await page.locator('.app-container').getAttribute('class'))) await toggle.click();
}

async function signIn(page, email) {
  await page.goto('/');
  await page.locator('.auth-email').fill(email);
  await page.locator('.auth-password').fill(password);
  await page.locator('.auth-login-btn').click();
}

test('walk the first-run flow and capture every step', async ({ browser }, testInfo) => {
  test.skip(!setupUrl || testInfo.project.name !== 'chromium-desktop', 'needs INKSTONE_UX_SETUP_URL on a fresh server');
  test.setTimeout(240_000);
  const owner = await open(browser, 'desktop');
  await owner.goto(setupUrl);
  await expect(owner.locator('.owner-password')).toBeVisible();
  await shot(owner, 'desktop-01-owner-setup');
  await owner.locator('.owner-password').fill(password);
  await owner.locator('.owner-password-confirmation').fill(password);
  await submitWithRecovery(owner, 'Continue', 'desktop-02-recovery-key');
  await expect(owner.locator('.explorer-new-btn')).toBeAttached({ timeout: 30_000 });
  await shot(owner, 'desktop-03-first-vault');

  await owner.locator('.explorer-new-btn').click();
  await owner.locator('.explorer-create-input').fill('Ideas.md');
  await owner.locator('.explorer-create-input').press('Enter');
  await expect(owner.locator('.page-surface')).toBeVisible({ timeout: 20_000 });
  await owner.keyboard.press('Enter');
  await owner.keyboard.type('First thoughts, written right away.');
  await shot(owner, 'desktop-04-first-note');

  await owner.locator('.settings-open-btn').click();
  await owner.locator('[data-settings-category="Sharing"]').click();
  await owner.locator('.invite-email').fill('guest@example.test');
  await owner.locator('.invite-btn').click();
  await expect(owner.locator('.invite-url')).not.toHaveValue('');
  const inviteUrl = await owner.locator('.invite-url').inputValue();
  await shot(owner, 'desktop-05-invite');
  await owner.locator('.settings-close-btn').click();

  const guest = await open(browser, 'mobile');
  await guest.goto(inviteUrl);
  await expect(guest.locator('.auth-email')).toBeVisible();
  await shot(guest, 'mobile-06-accept-invite');
  await guest.locator('.auth-email').fill('guest@example.test');
  await guest.locator('.auth-password').fill(password);
  if (await guest.locator('.auth-password-confirmation').count()) await guest.locator('.auth-password-confirmation').fill(password);
  await submitWithRecovery(guest, 'Register and accept', 'mobile-07-guest-recovery');
  await expect(guest.getByText('Awaiting key approval')).toBeVisible({ timeout: 20_000 });
  await shot(guest, 'mobile-08-awaiting-approval');

  await owner.locator('.settings-open-btn').click();
  await owner.locator('[data-settings-category="Sharing"]').click();
  await expect(owner.locator('.approve-key-request-btn')).toBeVisible({ timeout: 20_000 });
  await shot(owner, 'desktop-09-approve-device');
  await owner.locator('.approve-key-request-btn').click();
  await expect(owner.locator('.approve-key-request-btn')).toHaveCount(0, { timeout: 20_000 });
  await owner.locator('.settings-close-btn').click();
  await guest.reload();
  await expect(guest.locator('.explorer-new-btn')).toBeAttached({ timeout: 30_000 });
  await shot(guest, 'mobile-10-guest-home');
  await sidebar(guest);
  await shot(guest, 'mobile-11-guest-sidebar');

  const fresh = await open(browser, 'desktop');
  await fresh.goto('/');
  await expect(fresh.locator('.auth-email')).toBeVisible();
  await shot(fresh, 'desktop-12-sign-in');
  await signIn(fresh, ownerEmail);
  await expect(fresh.locator('.explorer-new-btn').or(fresh.locator('.unlock-password'))).toBeAttached({ timeout: 30_000 });
  await shot(fresh, 'desktop-13-fresh-device');

  const phone = await open(browser, 'mobile');
  await phone.goto('/');
  await expect(phone.locator('.auth-email')).toBeVisible();
  await shot(phone, 'mobile-14-sign-in');
  await signIn(phone, ownerEmail);
  await expect(phone.locator('.explorer-new-btn')).toBeAttached({ timeout: 30_000 });
  await shot(phone, 'mobile-15-home');
  await sidebar(phone);
  await phone.locator('.file-entry[data-path="Ideas.md"] .file-select-btn').click();
  await expect(phone.locator('.page-surface')).toBeVisible({ timeout: 20_000 });
  await shot(phone, 'mobile-16-note');

  const stranger = await open(browser, 'mobile');
  await stranger.goto('/');
  await expect(stranger.locator('.auth-email')).toBeVisible();
  const create = stranger.locator('.auth-mode-btn');
  if (await create.isVisible()) {
    await create.click();
    await shot(stranger, 'mobile-19-signup');
    await stranger.locator('.auth-email').fill('stranger@example.test');
    await stranger.locator('.auth-password').fill(password);
    await stranger.locator('.auth-password-confirmation').fill(password);
    await submitWithRecovery(stranger, 'Continue', 'mobile-20-signup-recovery');
    await expect(stranger.locator('.page-surface')).toBeVisible({ timeout: 30_000 });
    await shot(stranger, 'mobile-21-starter-note');
  }

  await owner.locator('.settings-open-btn').click();
  await shot(owner, 'desktop-17-settings');
  await owner.locator('.settings-close-btn').click();
  await owner.emulateMedia({ colorScheme: 'dark' });
  await owner.evaluate(() => document.documentElement.setAttribute('data-theme', 'dark'));
  await shot(owner, 'desktop-18-note-dark');
});
