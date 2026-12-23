import AxeBuilder from '@axe-core/playwright';
import { DAY, PLAY, expect, playing, shownTime, test, video } from '../fixtures.mjs';

const TIMEOUT = { timeout: 20_000 };
const state = page => page.locator('#save-state');
const line = page => page.locator('.recording[aria-current] small');
const job = page => page.locator('.job');
const accessible = async page => {
  // A toast is half transparent while it comes and goes.
  await expect(page.locator('#toast')).not.toHaveCSS('opacity', /^0\.\d+$/);
  const { violations } = await new AxeBuilder({ page }).analyze();
  expect(violations.map(v => `${v.id}: ${v.nodes.map(n => n.target + ' ' + n.failureSummary).join(', ')}`)).toEqual([]);
};
const whole = page => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
const slide = (page, id, value) => page.locator(id).fill(String(value));
const LONG = [[1, `${DAY}T08:00:00`, `${DAY}T09:00:00`]];

test('saving a recording, from the button to Admin', async ({ page, open, server }) => {
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(page.locator('#toast')).toHaveText('Saving to Proton Drive');
  await expect(page.locator('#save')).toHaveText('Saved', TIMEOUT);
  await expect(line(page)).toHaveText('Saved');
  await accessible(page);
  const { files } = await server.tell();
  expect(files).toHaveLength(1);
  expect(files[0][0]).toMatch(/^2026-12-10_08-00-00_Front-door_\w+\.mp4$/);
  await page.goto(`${server.url}/admin`);
  await expect(job(page)).toHaveCount(1);
  await expect(job(page)).toContainText('Front door');
  await expect(job(page)).toContainText('Dec 10, 2026, 8:00:00 AM to 8:01:00 AM');
  await expect(job(page).locator('.state')).toHaveText('Saved');
  await expect(job(page).locator('button')).toHaveText(['Save again']);
  await expect(page.locator('.proton')).toHaveAttribute('data-state', 'connected');
  await expect(page.locator('#admin')).toContainText('the only copy is on the recorder');
  await accessible(page);
  expect(await whole(page), 'nothing sticks out').toBe(true);
});

test('a save with gaps says so, and can be sent again', async ({ page, open, server }) => {
  await server.tell({ video: 'gap' });
  await open('/admin');
  await page.evaluate(() => fetch('/api/saves', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ camera: 1, start: '2026-12-10T08:00:00', end: '2026-12-10T08:01:00' }) }));
  // A gap is only believed when it is there twice. The second try comes by itself after a
  // random time, or at once with Retry.
  const done = () => expect(async () => {
    await job(page).getByText('Retry').click({ timeout: 100 }).catch(() => {});
    await expect(job(page).locator('.state')).toHaveText('Saved, with gaps. The recorder has no video for about 5 s of it.', { timeout: 1000 });
  }).toPass(TIMEOUT);
  await done();
  await accessible(page);
  expect(await whole(page), 'nothing sticks out').toBe(true);
  const { files } = await server.tell();
  expect(files).toHaveLength(1);
  const [answer] = await Promise.all([page.waitForResponse(/\/retry$/), job(page).getByText('Save again').click()]);
  expect((await answer.json()).state).not.toBe('saved');
  await done();
  expect((await server.tell()).files, 'the same file, under the same name').toEqual(files);
});

test('a save within one that is waiting is refused in words @once', async ({ page, open, server }) => {
  await server.tell({ uploads: ['hang'] });
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(state(page)).toContainText('Sending', TIMEOUT);
  await page.click('#trim');
  await slide(page, '#trim-to', 20);
  await page.click('#trim-save');
  await expect(page.locator('#toast')).toHaveText('This is part of a longer save that is still waiting');
});

test('trimming', async ({ page, open, server }) => {
  await open(PLAY);
  await playing(page);
  await page.click('#trim');
  await expect(page.locator('#trim-from')).toBeFocused();
  expect(await video(page).evaluate(v => v.paused), 'stands still').toBe(true);
  await slide(page, '#trim-from', 20);
  await slide(page, '#trim-to', 35);
  await expect(page.locator('#trim-length')).toHaveText('15 s');
  await expect.poll(() => shownTime(page), 'shows the picture at the handle').toBe(8 * 3600 + 35);
  await accessible(page);
  // Both handles can be reached with a finger, and move by touch or mouse.
  const box = await page.locator('#trim-track').boundingBox();
  expect(box.height).toBeGreaterThanOrEqual(44);
  await page.mouse.move(box.x + 22 + (box.width - 44) * 35 / 60 + 11, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 4, box.y + box.height / 2, { steps: 4 });
  await page.mouse.up();
  await expect(page.locator('#trim-end')).toHaveText('8:01:00 AM');
  await slide(page, '#trim-to', 35);
  await page.click('#trim-save');
  await expect(page.locator('#trimmer')).toBeHidden();
  await expect(line(page)).toHaveText('Part saved', TIMEOUT);
  const { opened } = await server.tell();
  expect(opened.some(([, start]) => start.endsWith('08:00:20'))).toBe(true);
});

test('Escape leaves trimming, then the player @once', async ({ page, open }) => {
  await open(PLAY);
  await playing(page);
  await page.click('#trim');
  await page.keyboard.press('ArrowRight');
  await expect(page.locator('#trim-start')).toHaveText('8:00:01 AM');
  await page.keyboard.press('Escape');
  await expect(page.locator('#trimmer')).toBeHidden();
  await expect(page.locator('#trim')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(page.locator('#player')).toBeHidden();
});

test('a recording that is too long to save whole opens Trim @once', async ({ page, open, server }) => {
  await server.tell({ recordings: LONG });
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(page.locator('#trimmer')).toBeVisible();
  await expect(page.locator('#trim-length')).toHaveText('15 min, the longest');
  await slide(page, '#trim-to', 2000);
  await expect(page.locator('#trim-start')).toHaveText('8:18:20 AM');
});

for (const cancel of [false, true]) {
  test(`trying again, ${cancel ? 'Cancel, then ' : ''}Retry @once`, async ({ page, open, server }) => {
    await server.tell({ uploads: ['network'] });
    await open(PLAY);
    await playing(page);
    await page.click('#save');
    await expect(state(page)).toContainText(/Trying again shortly.*Proton couldn’t be reached/, TIMEOUT);
    await expect(line(page)).toHaveText('Trying again shortly');
    await expect(page.locator('#save')).toHaveText('Saving');
    await page.goto(`${server.url}/admin`);
    await expect(job(page)).toHaveAttribute('data-look', 'trouble');
    if (cancel) {
      await job(page).getByText('Cancel').click();
      await expect(job(page).locator('.state')).toContainText('Cancelled', TIMEOUT);
      await expect(job(page).getByText('Cancel', { exact: true })).toHaveCount(0);
    }
    await job(page).getByText('Retry').click();
    await expect(job(page).locator('.state')).toHaveText('Saved', TIMEOUT);
    expect((await server.tell()).files).toHaveLength(1);
  });
}

test('signed out of Proton: says how to connect, then carries on @once', async ({ page, open, server }) => {
  await server.tell({ signed_out: true });
  await open(PLAY);
  await playing(page);
  await page.click('#save');
  await expect(state(page)).toContainText('Proton Drive is signed out', TIMEOUT);
  await page.goto(`${server.url}/admin`);
  await expect(page.locator('.proton')).toHaveAttribute('data-state', 'signed_out');
  await expect(page.locator('.proton code')).toHaveText('just proton-login');
  await accessible(page);
  await server.tell({ signed_out: false });
  await expect(page.locator('.proton')).toHaveAttribute('data-state', 'connected', TIMEOUT);
  await expect(job(page).locator('.state')).toHaveText('Saved', TIMEOUT);
});

test('Admin catches up after being offline @once', async ({ page, open, server }) => {
  await open('/admin');
  await expect(page.locator('.proton')).toBeVisible();
  await page.context().setOffline(true);
  await page.context().setOffline(false);
  await expect(page.locator('.proton')).toHaveAttribute('data-state', 'connected', TIMEOUT);
});

test.describe('without an uploader @once', () => {
  test.use({ uploader: false });
  test('all else works, and Admin says how to set it up', async ({ page, open, server }) => {
    await open(PLAY);
    await playing(page);
    await page.click('#save');
    await expect(page.locator('#toast')).toHaveText('Saving isn’t set up yet. Admin says how.');
    await expect(page.locator('#save')).toHaveText('Save');
    await page.goto(`${server.url}/admin`);
    await expect(page.locator('.proton code')).toHaveText(['just setup', 'just up', 'just proton-login']);
    await accessible(page);
  });
});
