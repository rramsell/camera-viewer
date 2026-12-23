// Pictures of every view and state, to look at. Run with `npm run shots`.
import { DAY, PLAY, expect, playing, test } from '../fixtures.mjs';

const shot = (page, info, name) => page.screenshot({ path: `screenshots/${info.project.name}/${name}.png` });
const live = page => expect(page.locator('#stage')).toHaveAttribute('data-state', 'playing');
const settled = page => expect(page.locator('.date[data-look=loading]')).toHaveCount(0);

test('sign-in', async ({ page, server }, info) => {
  await page.goto(`${server.url}/login`);
  await shot(page, info, 'signin');
  await page.fill('#pw', 'wrong');
  await page.click('button[type=submit]');
  await shot(page, info, 'signin-wrong');
  await page.goto(`${server.url}/login?ended`);
  await shot(page, info, 'signin-ended');
});

test('live', async ({ page, open, server }, info) => {
  await open('/');
  await live(page);
  await page.waitForTimeout(600);
  await shot(page, info, 'live');
  await page.click('#live-full');
  await page.waitForTimeout(500);
  await shot(page, info, 'live-full');
  await page.evaluate(() => document.exitFullscreen());
  await page.context().setOffline(true);
  await server.stop();
  await expect(page.locator('#stage')).toHaveAttribute('data-state', 'retry');
  await shot(page, info, 'live-offline');
});

test('recordings', async ({ page, open }, info) => {
  await open(`/recordings?date=${DAY}`);
  await settled(page);
  await expect(page.locator('.recording').first()).toBeVisible();
  await shot(page, info, 'recordings');
  if (info.project.name.startsWith('phone')) await page.screenshot({ path: `screenshots/${info.project.name}/recordings-whole.png`, fullPage: true });
  await page.locator('.mark:has(b)').first().click();
  await page.locator('#timeline').scrollIntoViewIfNeeded();
  await shot(page, info, 'recordings-zoomed');
});

test('player', async ({ page, open, server }, info) => {
  await open(PLAY);
  await playing(page);
  await page.waitForTimeout(800);
  await shot(page, info, 'player');
  await page.click('#player-full');
  await page.waitForTimeout(500);
  await shot(page, info, 'player-full');
});

test('no place free', async ({ page, open, server }, info) => {
  await server.tell({ busy: true });
  await open(PLAY);
  await expect(page.locator('#player-veil .problem')).toBeVisible();
  await shot(page, info, 'player-busy');
});

test('loading and failing', async ({ page, open, server }, info) => {
  await server.tell({ search: 'slow' });
  await open(`/recordings?date=${DAY}`);
  await expect(page.locator('.date[data-look=yes]').first()).toBeVisible();
  await shot(page, info, 'recordings-loading');
});

test('failed days', async ({ page, open, server }, info) => {
  await server.tell({ refused_days: ['2026-12-02', '2026-12-08', DAY] });
  await open(`/recordings?date=${DAY}`);
  await settled(page);
  await expect(page.locator('#day-notes .problem')).toBeVisible();
  await shot(page, info, 'recordings-failed');
  await page.screenshot({ path: `screenshots/${info.project.name}/recordings-failed-whole.png`, fullPage: true });
});

test('nothing recorded', async ({ page, open, server }, info) => {
  await server.tell({ recordings: [] });
  await open('/recordings');
  await expect(page.locator('.empty')).toBeVisible({ timeout: 20_000 });
  await shot(page, info, 'recordings-none');
});

test('admin', async ({ page, open, browser, server }, info) => {
  const phone = await browser.newContext({ ignoreHTTPSErrors: true, userAgent: 'Mozilla/5.0 (Linux; Android 16) Chrome/143.0 Mobile Safari/537.36' });
  await phone.request.post(`${server.url}/login`, { form: { password: server.password }, headers: { origin: server.url } });
  await phone.close();
  await open('/admin', { now: null });
  await expect(page.locator('.device')).toHaveCount(2);
  await expect(page.locator('.part')).toHaveCount(6);
  await shot(page, info, 'admin');
  await page.locator('[data-key=recorder-details]').click();
  await page.locator('[data-key=camera-1-details]').click();
  await page.screenshot({ path: `screenshots/${info.project.name}/admin-whole.png`, fullPage: true });
  await page.locator('[data-key=rename-1]').click();
  await shot(page, info, 'admin-rename');
  await server.tell({ forget_password: true });
  await page.click('#ask-done');
  await expect(page.locator('#ask-title')).toHaveText('Enter the password');
  await page.fill('#ask-input', 'wrong');
  await page.click('#ask-done');
  await expect(page.locator('#ask-problem')).not.toBeEmpty();
  await shot(page, info, 'admin-password');
});

test('admin with problems', async ({ page, open, server }, info) => {
  await server.tell({ login_ack: 12, signed_out: true });
  await open(`/recordings?date=${DAY}`);
  await expect(page.locator('.problem').first()).toBeVisible();
  await page.goto(`${server.url}/admin`);
  await expect(page.locator('.overall[data-look=bad]')).toBeVisible();
  await page.locator('[data-key=recorder-details]').click();
  await page.screenshot({ path: `screenshots/${info.project.name}/admin-problems-whole.png`, fullPage: true });
});

test('a save with gaps', async ({ page, open, server }, info) => {
  await server.tell({ video: 'gap' });
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(page.locator('#save-state')).toContainText('Trying again', { timeout: 20_000 });
  await page.evaluate(async () => {
    const { saves: [{ id }] } = await (await fetch('/api/saves')).json();
    await fetch(`/api/saves/${id}/retry`, { method: 'POST' });
  });
  await expect(page.locator('#save-state')).toContainText('with gaps', { timeout: 20_000 });
  await page.waitForTimeout(4000);
  await page.mouse.move(100, 100);
  await page.waitForTimeout(400);
  await shot(page, info, 'save-gaps');
  await page.goto(`${server.url}/admin`);
  await expect(page.locator('.job')).toHaveCount(1);
  await page.screenshot({ path: `screenshots/${info.project.name}/admin-gaps-whole.png`, fullPage: true });
});

test('sign-in after a sign-out that was not written down', async ({ page, server }, info) => {
  await page.goto(`${server.url}/login?unsaved`);
  await expect(page.locator('#unsaved')).toBeVisible();
  await shot(page, info, 'login-unsaved');
});

test('saving', async ({ page, open, server }, info) => {
  await server.tell({ uploads: ['', 'network'] });
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(page.locator('#toast')).toHaveClass(/show/);
  await page.waitForTimeout(250);
  await shot(page, info, 'save-toast');
  await expect(page.locator('#save')).toHaveText('Saved', { timeout: 20_000 });
  await page.mouse.move(100, 100); // Brings back controls that cover the video.
  await page.click('#next');
  await playing(page);
  await page.click('#save');
  await expect(page.locator('#save-state')).toContainText('Trying again', { timeout: 20_000 });
  await page.waitForTimeout(4000);
  await page.mouse.move(120, 100);
  await page.waitForTimeout(400);
  await shot(page, info, 'save-retrying');
  await page.click('#trim');
  await page.locator('#trim-from').fill('6');
  await page.locator('#trim-to').fill('15');
  await page.waitForTimeout(700);
  await shot(page, info, 'trim');
  await page.click('#trim-cancel');
  await page.click('#player-full');
  await page.click('#trim');
  await page.waitForTimeout(500);
  await shot(page, info, 'trim-full');
  await page.evaluate(() => document.exitFullscreen());
  await page.goto(`${server.url}/admin`);
  await expect(page.locator('.job')).toHaveCount(2);
  await shot(page, info, 'admin-saves');
  await page.screenshot({ path: `screenshots/${info.project.name}/admin-saves-whole.png`, fullPage: true });
});

test('signed out of Proton', async ({ page, open, server }, info) => {
  await server.tell({ signed_out: true });
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(page.locator('#save-state')).toContainText('Waiting for Proton Drive', { timeout: 20_000 });
  await page.goto(`${server.url}/admin`);
  await expect(page.locator('.proton[data-state=signed_out]')).toBeVisible();
  await shot(page, info, 'admin-signed-out');
});

test.describe('no uploader', () => {
  test.use({ uploader: false });
  test('not set up', async ({ page, open }, info) => {
    await open('/admin');
    await expect(page.locator('.proton[data-state=not_set_up]')).toBeVisible();
    await shot(page, info, 'admin-not-set-up');
  });
});
