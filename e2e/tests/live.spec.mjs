// What live view did before the redesign, and must go on doing.
import { expect, playing, PLAY, test } from '../fixtures.mjs';

const stage = page => page.locator('#stage');
const live = page => expect(stage(page)).toHaveAttribute('data-state', 'playing');
const name = page => page.locator('#live-name');
const hide = (page, hidden) => page.evaluate(h => {
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => h });
  document.dispatchEvent(new Event('visibilitychange'));
}, hidden);

test('keys, swipes and quality @once', async ({ page, open }) => {
  const asked = [];
  page.on('websocket', s => asked.push(new URL(s.url()).pathname + new URL(s.url()).search));
  await open('/');
  await live(page);
  await page.keyboard.press('3');
  await expect(name(page)).toHaveText('Garden');
  await page.keyboard.press('ArrowLeft');
  await expect(name(page)).toHaveText('Courtyard');
  await page.keyboard.press('ArrowRight');
  await expect(name(page)).toHaveText('Garden');
  const swipe = (from, to) => stage(page).evaluate((s, [a, b]) => {
    const touch = x => new Touch({ identifier: 1, target: s, clientX: x, clientY: 100 });
    s.dispatchEvent(new TouchEvent('touchstart', { touches: [touch(a)], changedTouches: [touch(a)] }));
    s.dispatchEvent(new TouchEvent('touchend', { touches: [], changedTouches: [touch(b)] }));
  }, [from, to]);
  await swipe(250, 100);
  await expect(name(page)).toHaveText('Garage');
  await swipe(100, 130);
  await expect(name(page)).toHaveText('Garage');
  await swipe(100, 250);
  await expect(name(page)).toHaveText('Garden');
  await page.click('[data-quality=sub]');
  await live(page);
  expect(asked.at(-1)).toBe('/ws/3?q=sub');
  await page.reload();
  await live(page);
  expect(asked.at(-1), 'the choice is remembered').toBe('/ws/3?q=sub');
  await page.keyboard.press('f');
  await expect.poll(() => page.evaluate(() => document.fullscreenElement?.id)).toBe('stage');
  await page.click('#live-unfull');
  await expect.poll(() => page.evaluate(() => !!document.fullscreenElement)).toBe(false);
});

test('saves a picture @once', async ({ page, open }) => {
  await open('/');
  await live(page);
  const [file] = await Promise.all([page.waitForEvent('download'), page.click('#picture')]);
  expect(file.suggestedFilename()).toMatch(/^Front-door-2026-12-15-\d\d-\d\d-\d\d\.jpg$/);
});

test('stops while hidden or on another view @once', async ({ page, open }) => {
  let openSockets = 0;
  page.on('websocket', s => { openSockets++; s.on('close', () => openSockets--); });
  await open('/');
  await live(page);
  await hide(page, true);
  await expect.poll(() => openSockets).toBe(0);
  await hide(page, false);
  await live(page);
  expect(openSockets).toBe(1);
  await page.click('[data-view=admin]');
  await expect.poll(() => openSockets).toBe(0);
  await page.goBack();
  await live(page);
});

test('reconnects by itself @once', async ({ page, open }) => {
  const sockets = [];
  await page.routeWebSocket(/\/ws\/\d/, s => { sockets.push([s, s.connectToServer()]); });
  await open('/');
  await live(page);
  await sockets[0][1].close();
  await sockets[0][0].close({ code: 1011 });
  await expect(stage(page)).toHaveAttribute('data-state', 'retry');
  await expect(page.locator('#live-status')).toHaveText('Reconnecting');
  await live(page);
  expect(sockets.length).toBe(2);
});

/** Lets the test hold back what the server sends, while every connection stays open. */
async function silence(page, quiet) {
  const state = { quiet, sockets: 0 };
  await page.routeWebSocket(/\/ws\/\d/, s => {
    state.sockets++;
    s.connectToServer().onMessage(m => { if (!state.quiet) s.send(m); });
  });
  return state;
}

test('a picture that stands still is not called live @once', async ({ page, open }) => {
  const net = await silence(page, false);
  await open('/');
  await live(page);
  net.quiet = true;
  const since = Date.now();
  await expect(page.locator('#live-status')).toHaveText('Reconnecting');
  expect(Date.now() - since).toBeGreaterThan(3000);
  expect(Date.now() - since).toBeLessThan(8000);
  net.quiet = false;
  await live(page);
  expect(net.sockets).toBe(2);
  await page.waitForTimeout(6500);
  await expect(stage(page), 'it stays live').toHaveAttribute('data-state', 'playing');
  expect(net.sockets).toBe(2);
});

test('old video that is sent again is not called live either @once', async ({ page, open }) => {
  let sockets = 0;
  await page.routeWebSocket(/\/ws\/\d/, s => {
    const mine = ++sockets;
    let sent = 0;
    // From the second on: the first second of video, then nothing.
    s.connectToServer().onMessage(m => { if (mine === 1 ? sent++ < 20 : sent++ < 6) s.send(m); });
  });
  await open('/');
  await live(page);
  await expect(stage(page)).toHaveAttribute('data-state', 'retry');
  const states = await page.evaluate(() => new Promise(done => {
    const seen = new Set(), stage = document.getElementById('stage');
    new MutationObserver(() => seen.add(stage.dataset.state)).observe(stage, { attributeFilter: ['data-state'] });
    setTimeout(() => done([...seen]), 8000);
  }));
  expect(sockets).toBeGreaterThan(1);
  expect(states).not.toContain('playing');
});

test('a slow start and waking up are not taken for a stall @once', async ({ page, open }) => {
  const net = { sockets: 0 }, held = [];
  await page.routeWebSocket(/\/ws\/\d/, s => {
    net.sockets++;
    let ready = false;
    s.connectToServer().onMessage(m => { if (ready) s.send(m); else held.push(m); });
    setTimeout(() => { ready = true; held.splice(0).forEach(m => s.send(m)); }, 7000);
  });
  await open('/');
  await page.waitForTimeout(6000);
  await expect(stage(page)).toHaveAttribute('data-state', 'connecting');
  await live(page);
  expect(net.sockets).toBe(1);
  await hide(page, true);
  await page.waitForTimeout(6500);
  expect(net.sockets, 'nothing happens while hidden').toBe(1);
  await hide(page, false);
  await live(page);
  expect(net.sockets).toBe(2);
});

test('signed out while watching @once', async ({ page, open, server }) => {
  await open('/');
  await live(page);
  await server.tell({ sign_out: true });
  await expect(page).toHaveURL(/\/login\?ended$/);
});

test('offline and back @once', async ({ page, open }) => {
  await open('/');
  await live(page);
  await page.context().setOffline(true);
  await expect(page.locator('#offline')).toBeVisible();
  await page.context().setOffline(false);
  await expect(page.locator('#offline')).toBeHidden();
  await live(page);
});

test('devices: removing others, and signing out @once', async ({ page, open, server, browser }) => {
  const other = await browser.newContext({ ignoreHTTPSErrors: true });
  await other.request.post(`${server.url}/login`, { form: { password: server.password }, headers: { origin: server.url } });
  await open('/admin', { now: null });
  await expect(page.locator('.device')).toHaveCount(2);
  await page.getByRole('button', { name: /^Remove / }).click();
  await expect(page.locator('.device')).toHaveCount(1);
  expect((await other.request.get(`${server.url}/api/devices`)).status()).toBe(401);
  await expect(page.locator('#remove-others')).toBeHidden();
  await other.close();
  await page.getByRole('button', { name: 'Sign out of this device' }).click();
  await expect(page).toHaveURL(/\/login/);
});

test('headers on every page, and nothing without signing in @once', async ({ page, open, server }) => {
  const check = async (path, status) => {
    const reply = await page.context().request.get(server.url + path, { maxRedirects: 0 });
    expect([path, reply.status()]).toEqual([path, status]);
    const headers = reply.headers(), policy = headers['content-security-policy'];
    expect(policy).toContain("default-src 'none'");
    expect(policy).toContain("frame-ancestors 'none'");
    expect(policy).not.toContain('unsafe');
    expect(headers['x-content-type-options']).toBe('nosniff');
    expect(headers['referrer-policy']).toBe('same-origin');
  };
  for (const path of ['/', '/recordings', '/admin']) await check(path, 303);
  for (const path of ['/api/devices', `/api/recordings?date=2026-12-10`]) await check(path, 401);
  await check('/login', 200);
  await check('/nowhere', 404);
  await open(PLAY);
  await playing(page);
  for (const path of ['/', '/recordings', '/admin', '/login', '/api/devices']) await check(path, path === '/login' ? 303 : 200);
});
