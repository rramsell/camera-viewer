// Every test gets its own server with invented recordings, and a page that must
// neither break the Content-Security-Policy nor ask another host for anything.
import { test as base, expect } from '@playwright/test';
import { startServer } from './server.mjs';

export { expect };
export const HTML_NAME = '<img src=x onerror=alert(1)>';
export const NOW = '2026-12-15T14:20:00';
export const DAY = '2026-12-10';

const two = n => String(n).padStart(2, '0');
const at = (day, seconds) => `${day}T${two(Math.floor(seconds / 3600))}:${two(Math.floor(seconds / 60) % 60)}:${two(seconds % 60)}`;

/** A month like a real one: short clips, crowded at some hours, and two empty days. */
export function month() {
  const list = [[1, `${DAY}T08:00:00`, `${DAY}T08:01:00`], [2, `${DAY}T08:03:00`, `${DAY}T08:03:20`], [1, `${DAY}T17:30:00`, `${DAY}T17:30:40`]];
  let seed = 7;
  const next = max => (seed = (seed * 48271) % 2147483647) % max;
  for (let d = 1; d <= 15; d++) {
    if (d === 4 || d === 5) continue;
    for (let i = 0; i < 6 + next(8); i++) {
      const start = (d === 15 ? 6 : 9) * 3600 + next((d === 15 ? 7 : 8) * 3600);
      const day = `2026-12-${two(d)}`;
      list.push([1 + next(4), at(day, start), at(day, start + 8 + next(90))]);
    }
  }
  return list.sort((a, b) => a[0] - b[0] || a[1].localeCompare(b[1]));
}

export const test = base.extend({
  names: ['1=Front door,2=Courtyard,3=Garden,4=Garage', { option: true }],
  /** Whether the viewer has the token of an uploader. */
  uploader: [true, { option: true }],
  server: async ({ names, uploader }, use, info) => {
    const server = await startServer(names, uploader);
    await server.tell({ recordings: month() });
    await use(server);
    if (info.status !== info.expectedStatus) await info.attach('server log', { body: server.log() });
    await server.close();
  },
  /** Things that the page did and must not have. */
  faults: [async ({ page, server }, use) => {
    const faults = [];
    page.on('console', m => { if (/content security policy/i.test(m.text())) faults.push(m.text()); });
    page.on('pageerror', e => faults.push(`error: ${e.stack}`));
    page.on('request', r => { if (/^(https?|wss?):/.test(r.url()) && !r.url().startsWith(server.url)) faults.push(r.url()); });
    page.on('websocket', s => { if (!s.url().startsWith(server.url.replace('https', 'wss'))) faults.push(s.url()); });
    page.on('dialog', d => { faults.push(`dialog: ${d.message()}`); d.dismiss(); });
    await use(faults);
    expect(faults).toEqual([]);
  }, { auto: true }],
  /** Signs in, and opens a path. */
  open: async ({ page, server }, use) => {
    await use(async (path = '/', { now = NOW } = {}) => {
      if (now) await page.clock.setFixedTime(new Date(`${now}-05:00`));
      const reply = await page.context().request.post(`${server.url}/login`, {
        form: { password: server.password, remember: 'on' }, headers: { origin: server.url }, maxRedirects: 0,
      });
      expect(reply.status()).toBe(303);
      await page.goto(server.url + path);
    });
  },
});

export const video = page => page.locator('#player-screen video');
/** Seconds of the DVR's day on the player's display. */
export async function shownTime(page) {
  const [, h, m, s, half] = (await page.locator('#stamp').textContent()).match(/(\d+):(\d\d):(\d\d) ([AP])M$/);
  return (h % 12 + (half === 'P' ? 12 : 0)) * 3600 + m * 60 + Number(s);
}
export const playing = page => expect.poll(() => video(page).evaluate(v => !v.paused && v.currentTime > 0.3 && v.videoWidth).catch(() => false)).toBe(1280);
export const PLAY = `/recordings?date=${DAY}&play=1@${DAY}T08:00:00`;
