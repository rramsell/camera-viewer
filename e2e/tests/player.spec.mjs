import { DAY, PLAY, expect, playing, shownTime, test, video } from '../fixtures.mjs';

const problem = page => page.locator('#player-veil .problem');
const paused = page => video(page).evaluate(v => v.paused);
const START = 8 * 3600;
const scrubTo = (page, seconds) => page.locator('#scrub').evaluate((s, v) => {
  s.value = v;
  s.dispatchEvent(new Event('input', { bubbles: true }));
}, seconds);
const letGo = page => page.locator('#scrub').evaluate(s => s.dispatchEvent(new Event('change', { bubbles: true })));

test('play, pause, back 10 s, speed @once', async ({ page, open }) => {
  await open(PLAY);
  await playing(page);
  await page.click('#play');
  expect(await paused(page)).toBe(true);
  const at = await shownTime(page);
  await page.waitForTimeout(700);
  expect(await shownTime(page), 'stands still while paused').toBe(at);
  await page.click('#play');
  await expect.poll(() => shownTime(page)).toBeGreaterThan(at);
  await scrubTo(page, 20);
  await letGo(page);
  await expect.poll(() => shownTime(page)).toBeGreaterThanOrEqual(START + 21);
  await page.click('#back10');
  await expect.poll(() => shownTime(page)).toBeLessThan(START + 15);
  await page.click('#speed');
  await expect(page.locator('#speed')).toHaveText('2×');
  expect(await video(page).evaluate(v => v.playbackRate)).toBe(2);
});

test('only the newest of many seeks wins @once', async ({ page, open, server }) => {
  await server.tell({ recordings: [[1, `${DAY}T08:00:00`, `${DAY}T08:20:00`]] });
  await open(PLAY);
  await playing(page);
  const before = (await server.tell()).playbacks;
  for (let i = 0; i < 40; i++) { await scrubTo(page, 100 + i * 20); await page.waitForTimeout(15); }
  await scrubTo(page, 600);
  await letGo(page);
  await expect.poll(() => shownTime(page)).toBeGreaterThanOrEqual(START + 601);
  await page.waitForTimeout(500);
  expect(await shownTime(page)).toBeLessThan(START + 610);
  await playing(page);
  const { playbacks, opened } = await server.tell();
  expect(playbacks - before, 'passing places are not opened').toBeLessThan(12);
  expect(opened.at(-1)[1]).toMatch(/T08:(09:5\d|10:00)/);
  await expect(page.locator('#player-screen video')).toHaveCount(1);
});

test('next and previous, and the end of a recording @once', async ({ page, open }) => {
  await open(PLAY);
  await playing(page);
  await expect(page.locator('#previous')).toBeDisabled();
  await page.click('#next');
  await expect(page.locator('#player-name')).toHaveText('Courtyard');
  await playing(page);
  await scrubTo(page, 17);
  await letGo(page);
  await expect(page.locator('#player')).toHaveAttribute('data-state', 'finished', { timeout: 15_000 });
  expect(await shownTime(page)).toBe(START + 200);
  await page.click('#play');
  await expect.poll(() => shownTime(page)).toBeLessThan(START + 190);
  await playing(page);
  await page.click('#previous');
  await expect(page.locator('#player-name')).toHaveText('Front door');
});


// Each error, as the recorder or the server causes it.
const errors = {
  busy: { busy: true },
  failed: { video: 'refuse' },
  lost: { video: 'stall' },
};
for (const [code, cause] of Object.entries(errors)) {
  test(`error: ${code}, then Retry @once`, async ({ page, open, server }) => {
    await server.tell(cause);
    await open(PLAY);
    await expect(problem(page)).toHaveAttribute('data-code', code, { timeout: 30_000 });
    await server.tell({ busy: false, video: 'normal' });
    await problem(page).getByRole('button').click();
    await playing(page);
    await expect(problem(page)).toHaveCount(0);
  });
}

// The rest can't be caused in a test's time, so the socket says so itself.
for (const code of ['login_refused', 'unreachable', 'empty', 'paused', 'bad_request', 'invented_later']) {
  test(`error: ${code} @once`, async ({ page, open }) => {
    let failing = true;
    await page.routeWebSocket(/\/ws\/playback\//, socket => {
      if (!failing) { socket.connectToServer(); return; }
      socket.send(JSON.stringify({ type: 'error', code }));
      socket.close({ code: 4002 });
    });
    await open(PLAY);
    await expect(problem(page)).toHaveAttribute('data-code', code);
    expect((await problem(page).locator('b').textContent()).length).toBeGreaterThan(8);
    failing = false;
    await problem(page).getByRole('button').click();
    await playing(page);
  });
}

test('a lost connection comes back at the same place @once', async ({ page, open }) => {
  const sockets = [];
  await page.routeWebSocket(/\/ws\/playback\//, socket => {
    const server = socket.connectToServer();
    sockets.push({ socket, server, url: socket.url() });
  });
  await open(PLAY);
  await playing(page);
  await expect.poll(() => shownTime(page)).toBeGreaterThanOrEqual(START + 2);
  await sockets[0].server.close();
  await sockets[0].socket.close({ code: 1011 });
  await expect.poll(() => sockets.length).toBe(2);
  await playing(page);
  expect(await shownTime(page)).toBeGreaterThanOrEqual(START + 2);
  await expect(problem(page)).toHaveCount(0);
});

test('signed out during playback @once', async ({ page, open, server }) => {
  await open(PLAY);
  await playing(page);
  await server.tell({ sign_out: true });
  await expect(page).toHaveURL(/\/login\?ended$/);
  await expect(page.locator('#ended')).toBeVisible();
});

test('hidden page gives up the stream and comes back in place @once', async ({ page, open }) => {
  let sockets = 0, closed = 0;
  page.on('websocket', s => { if (s.url().includes('playback')) { sockets++; s.on('close', () => closed++); } });
  await open(PLAY.replace('T08:00:00', 'T08:00:00'));
  await playing(page);
  await expect.poll(() => shownTime(page)).toBeGreaterThanOrEqual(START + 2);
  const hide = hidden => page.evaluate(h => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => h });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
  await hide(true);
  await expect.poll(() => closed).toBe(1);
  const at = await shownTime(page);
  await hide(false);
  await playing(page);
  expect(sockets).toBe(2);
  expect(await shownTime(page)).toBeGreaterThanOrEqual(at - 1);
  expect(await shownTime(page)).toBeLessThan(at + 5);
});

test('paused for over 30 s gives up the stream, and playing goes on in place @once', async ({ page, open }) => {
  let closed = 0;
  page.on('websocket', s => { if (s.url().includes('playback')) s.on('close', () => closed++); });
  await page.clock.install({ time: new Date(`${DAY}T12:00:00-05:00`) });
  await open(PLAY, { now: null });
  await playing(page);
  await page.click('#play');
  const at = await shownTime(page);
  await page.clock.fastForward(29_000);
  expect(closed).toBe(0);
  await page.clock.fastForward(2000);
  await expect.poll(() => closed).toBe(1);
  await page.click('#play');
  await playing(page);
  expect(await shownTime(page)).toBeGreaterThanOrEqual(at - 1);
  expect(await shownTime(page)).toBeLessThan(at + 5);
});

test('Back closes full screen, then the player, then goes to Live @once', async ({ page, open }) => {
  await open('/');
  await page.click('[data-view=recordings]');
  await page.locator('.date[data-date="2026-12-10"]').click();
  await page.locator('.recording').first().click();
  await playing(page);
  await page.click('#player-full');
  await expect.poll(() => page.evaluate(() => !!document.fullscreenElement)).toBe(true);
  await page.goBack();
  await expect.poll(() => page.evaluate(() => !!document.fullscreenElement)).toBe(false);
  await expect(page.locator('#player')).toBeVisible();
  await playing(page);
  await page.goBack();
  await expect(page.locator('#player')).toBeHidden();
  await expect(page).toHaveURL(/recordings\?date=2026-12-10$/);
  await page.goBack();
  await expect(page.locator('#live')).toBeVisible();
  await expect(page).toHaveURL(/\/$/);
});

test('leaving full screen without Back leaves no entry behind @once', async ({ page, open }) => {
  await open('/');
  await page.click('[data-view=recordings]');
  await page.locator('.recording').first().click();
  await playing(page);
  // As Android's Back does: it leaves full screen without touching the history.
  await page.click('#player-full');
  await expect.poll(() => page.evaluate(() => !!document.fullscreenElement)).toBe(true);
  await page.evaluate(() => document.exitFullscreen());
  await expect.poll(() => page.evaluate(() => !!history.state?.full)).toBe(false);
  await page.goBack();
  await expect(page.locator('#player')).toBeHidden();
  await expect(page.locator('#recordings')).toBeVisible();
});

test('turning the phone does not restart the video @once', async ({ page, open, server }) => {
  await open(PLAY);
  await playing(page);
  await video(page).evaluate(v => { v.mark = 'same'; });
  const { playbacks } = await server.tell(), at = await shownTime(page);
  await page.setViewportSize({ width: 844, height: 390 });
  const box = await page.locator('#player-screen').boundingBox();
  expect([box.width, box.height]).toEqual([844, 390]);
  await expect(page.locator('#player'), 'controls hide').toHaveClass(/idle/);
  await page.setViewportSize({ width: 390, height: 844 });
  await expect.poll(() => shownTime(page)).toBeGreaterThan(at);
  expect(await video(page).evaluate(v => v.mark)).toBe('same');
  expect((await server.tell()).playbacks).toBe(playbacks);
});

test('reloading carries on from the same place @once', async ({ page, open, server }) => {
  await open(PLAY);
  await playing(page);
  await scrubTo(page, 30);
  await letGo(page);
  await expect.poll(() => shownTime(page)).toBeGreaterThanOrEqual(START + 31);
  await page.reload();
  await playing(page);
  expect(await shownTime(page)).toBeGreaterThanOrEqual(START + 30);
  await page.click('#player-close');
  await expect(page.locator('#player')).toBeHidden();
  await server.tell();
});
