// Admin: health, renaming, restarting, and the password for changes.
import { DAY, HTML_NAME, expect, test } from '../fixtures.mjs';

const part = (page, key) => page.locator(`[data-part="${key}"]`);
const stage = page => expect(page.locator('#stage')).toHaveAttribute('data-state', 'playing');
const rename = async (page, id, name) => {
  await page.click(`[data-key=rename-${id}]`);
  await page.fill('#ask-input', name);
  await page.click('#ask-done');
};

test('looking at Admin starts no camera and no login @once', async ({ page, open, server }) => {
  const asked = [];
  page.on('request', r => asked.push(new URL(r.url()).pathname));
  page.on('websocket', s => asked.push(new URL(s.url()).pathname));
  await open('/admin', { now: null });
  await expect(page.locator('.part')).toHaveCount(6);
  // Longer than one round of asking.
  await page.waitForResponse(r => r.url().endsWith('/api/health'));
  await page.waitForResponse(r => r.url().endsWith('/api/health'));
  expect(asked.filter(path => /^\/(snap|ws|api\/recordings)/.test(path))).toEqual([]);
  await expect(part(page, 'camera-1')).not.toContainText('Live now');
  await expect(part(page, 'recorder')).not.toContainText('signed in');
  await expect(page.locator('.overall')).toContainText('No problems found');
  await page.click('[data-key=viewer-details]');
  await expect(part(page, 'viewer').locator('dd').last()).toHaveText('0');
  await page.click('[data-key=recorder-details]');
  await expect(part(page, 'recorder').locator('dd').nth(1)).toContainText('not used yet');
  expect(server.log()).not.toMatch(/viewer connected|recordings:/);
});

test('a camera that someone watches is live, and can be restarted @once', async ({ page, open, server }) => {
  await open('/', { now: null });
  await stage(page);
  const admin = await page.context().newPage();
  await admin.goto(`${server.url}/admin`);
  await expect(part(admin, 'camera-1')).toContainText('Live now');
  await expect(part(admin, 'camera-1')).toContainText('1 viewer');
  await admin.click('[data-key=camera-1-details]');
  await expect(part(admin, 'camera-1')).toContainText('pictures/s', { timeout: 20_000 });
  await expect(part(admin, 'camera-1').locator('details'), 'stays open').toHaveAttribute('open', '');
  await expect(admin.locator('[data-key=restart-2]')).toHaveCount(0);
  await admin.click('[data-key=restart-1]');
  await expect(admin.locator('#toast')).toHaveText('Restarting Front door');
  await page.bringToFront();
  await expect(page.locator('#stage')).not.toHaveAttribute('data-state', 'playing');
  await stage(page);
});

test('a new name shows everywhere at once, as text @once', async ({ page, open, server }) => {
  await open('/admin', { now: null });
  await rename(page, 2, HTML_NAME);
  await expect(page.locator('#toast')).toHaveText('Camera renamed');
  await expect(part(page, 'camera-2').locator('b')).toHaveText(HTML_NAME);
  await expect(page.locator('[data-key=rename-2]')).toBeFocused();
  await page.click('[data-view=live]');
  await expect(page.locator('.camera .name').nth(1)).toHaveText(HTML_NAME);
  await page.click('[data-view=recordings]');
  await expect(page.locator('.chip').nth(2)).toHaveText(HTML_NAME);
  await page.goto(`${server.url}/recordings?date=${DAY}`);
  await expect(page.locator('.chip').nth(2)).toHaveText(HTML_NAME);
  await page.goto(`${server.url}/admin`);
  await rename(page, 2, '');
  await expect(part(page, 'camera-2').locator('b')).toHaveText('Courtyard');
});

test('after a while the password is needed again @once', async ({ page, open, server, browser }) => {
  const other = await browser.newContext({ ignoreHTTPSErrors: true });
  await other.request.post(`${server.url}/login`, { form: { password: server.password }, headers: { origin: server.url } });
  await open('/admin', { now: null });
  await expect(page.locator('.device')).toHaveCount(2);
  await server.tell({ forget_password: true });
  await rename(page, 1, 'Porch');
  await expect(page.locator('#ask-title')).toHaveText('Enter the password');
  await expect(page.locator('#ask-input')).toHaveAttribute('type', 'password');
  await page.fill('#ask-input', 'wrong');
  await page.keyboard.press('Enter');
  await expect(page.locator('#ask-problem')).toHaveText('That password isn’t right.');
  await page.keyboard.press('Escape');
  await expect(page.locator('#ask')).toBeHidden();
  await expect(part(page, 'camera-1').locator('b'), 'nothing changed').toHaveText('Front door');

  await page.locator('.device .button').click();
  await page.fill('#ask-input', server.password);
  await page.click('#ask-done');
  await expect(page.locator('#toast')).toHaveText('Device signed out');
  await expect(page.locator('.device')).toHaveCount(1);
  // Good for a while now.
  await rename(page, 1, 'Porch');
  await expect(part(page, 'camera-1').locator('b')).toHaveText('Porch');
  await expect(page.locator('#ask')).toBeHidden();
  await server.tell({ forget_password: true });
  await page.click('form[action="/logout"] button');
  await expect(page, 'signing out never asks').toHaveURL(/\/login/);
  await other.close();
});

test('a change that cannot be written down says so @once', async ({ page, open, server, browser }) => {
  const other = await browser.newContext({ ignoreHTTPSErrors: true });
  await other.request.post(`${server.url}/login`, { form: { password: server.password, remember: 'on' }, headers: { origin: server.url } });
  await open('/admin', { now: null });
  await expect(page.locator('.device')).toHaveCount(2);
  await server.tell({ unwritable: true });
  await rename(page, 1, 'Porch');
  await expect(page.locator('#toast')).toContainText('may be undone when the viewer restarts');
  await expect(part(page, 'camera-1').locator('b')).toHaveText('Porch');
  await page.getByRole('button', { name: /^Remove / }).click();
  await expect(page.locator('#toast')).toHaveText(/^Device signed out for now\. .*may be undone/);
  await expect(page.locator('.device')).toHaveCount(1);
  expect((await other.request.get(`${server.url}/api/health`)).status()).toBe(401);
  await page.getByRole('button', { name: 'Sign out of this device' }).click();
  await expect(page.locator('#unsaved')).toBeVisible();
  await expect(page.locator('#ended')).toBeHidden();
  await other.close();
});

test('problems come first, in plain words @once', async ({ page, open, server }) => {
  await server.tell({ login_ack: 12 });
  await open(`/recordings?date=${DAY}`);
  await expect(page.locator('.problem').first()).toBeVisible();
  await page.goto(`${server.url}/admin`);
  await expect(page.locator('.overall')).toHaveAttribute('data-look', 'bad');
  await expect(part(page, 'recorder')).toContainText('just setup');
  await expect(part(page, 'recorder').locator('dl')).toBeHidden();
  await page.click('[data-key=recorder-details]');
  await expect(part(page, 'recorder').locator('dl')).toContainText('port');
});
