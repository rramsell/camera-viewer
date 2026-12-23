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
  await shot(page, info, 'admin');
});
